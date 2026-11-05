//! 内部跳转、条件分支和发布完整状态的冷出口。

mod calls;
mod condition;
mod native;
mod range;
mod x64;

pub(super) use calls::ReturnLabels;
pub(super) use condition::DeferredCondition;
pub(super) use native::NativeLabels;
pub(super) use range::{BranchLayout, BranchSite};
pub(super) use x64::AtomicResume;

use super::{CompileError, Compiler};
use crate::{
    ir::*,
    recovery::{Binding, Layout, Location, Pc},
    source::Isa,
    state::Frame,
};
use dynasm::dynasm;
use dynasmrt::{DynasmApi, DynasmLabelApi};

impl Compiler {
    pub(super) fn branch(
        &mut self,
        instruction: &Instruction,
        kind: ExitKind,
        target: Value,
        condition: Option<Condition>,
    ) -> Result<(), CompileError> {
        if self.isa == Isa::X64 && matches!(kind, ExitKind::Call | ExitKind::Return) {
            return Err(CompileError::Unsupported(
                "x64 CALL/RET require explicit guest stack effects",
            ));
        }
        if self.isa == Isa::A64 && condition.is_none() {
            if kind == ExitKind::Call
                && self.local_returns.contains(instruction.next_pc())
                && let Value::Immediate(pc) = target
                && let Some(label) = self.labels.get(&pc).copied()
            {
                self.local_call(instruction, pc, label);
                return Ok(());
            }
            if kind == ExitKind::Return && self.local_return(target)? {
                return Ok(());
            }
        }
        if kind == ExitKind::Jump
            && let Value::Immediate(target_pc) = target
            && (self.isa == Isa::A64
                || self
                    .x64_address_width
                    .expect("validated x64 target")
                    .is_canonical(target_pc))
            && let Some(label) = self.labels.get(&target_pc).copied()
        {
            if let Some(condition) = condition {
                self.condition(condition, label)?;
            } else {
                dynasm!(self.code; .arch aarch64; b =>label);
            }
            return Ok(());
        }
        let fallthrough = self.code.new_dynamic_label();
        if let Some(condition) = condition {
            let taken = self.code.new_dynamic_label();
            self.condition(condition, taken)?;
            dynasm!(self.code; .arch aarch64; b =>fallthrough; =>taken);
        }
        if kind == ExitKind::Call {
            let constant = match target {
                Value::Immediate(value) => Some(value),
                _ => None,
            };
            let target = match target {
                Value::Immediate(value) => {
                    self.guest_constant(16, value);
                    16
                }
                target => self.read(target, 16)?,
            };
            self.store64(target, Frame::PC);
            let layout = self.layout(Layout {
                bindings: vec![Binding {
                    register: Register::Gpr(30),
                    location: Location::GuestPc(instruction.next_pc()),
                }],
                complete_binary: None,
                ..Layout::default()
            });
            self.checkpoint(Pc::Target, layout, false);
            self.guest_constant(30, instruction.next_pc());
            self.exit_saved(kind, instruction.length, constant);
        } else if self.isa == Isa::X64 && kind == ExitKind::Jump {
            self.x64_jump(instruction, Operand::Value(target))?;
        } else {
            self.exit(kind, target, instruction.length)?;
        }
        self.code.dynamic_label(fallthrough);
        Ok(())
    }

    pub(super) fn exit(
        &mut self,
        kind: ExitKind,
        target: Value,
        length: u8,
    ) -> Result<(), CompileError> {
        if kind == ExitKind::CacheSync && (self.isa != Isa::A64 || length != 4) {
            return Err(CompileError::Unsupported("A64 cache synchronization exit"));
        }
        let constant = match target {
            Value::Immediate(value) => Some(value),
            _ => None,
        };
        let target = match target {
            Value::Immediate(value) => {
                self.guest_constant(16, value);
                16
            }
            target => self.read(target, 16)?,
        };
        self.store64(target, Frame::PC);
        self.exit_saved(kind, length, constant);
        Ok(())
    }

    /// x64rt 的 ISA 切换出口在原生调用内经 Frame 中的入口切换，见 runtime::gate：
    /// A64 进入 x64 与 x64 syscall 走通用 gate；INT3 先尝试 bridge 直接调用，直接调用
    /// 的 A64 返回点恢复 x64。
    const fn gate_door(isa: Isa, kind: ExitKind) -> Option<u32> {
        match (isa, kind) {
            (Isa::A64, ExitKind::X64rtEnter) | (Isa::X64, ExitKind::Syscall) => Some(Frame::GATE),
            (Isa::X64, ExitKind::X64Breakpoint) | (Isa::A64, ExitKind::X64rtReturn) => {
                Some(Frame::BRIDGE)
            }
            _ => None,
        }
    }

    /// 目标已在 Frame.pc；constant 是编译期已知的同一目标。可衔接出口按
    /// Pc::Target 恢复（目标已提交），出口类型只在回 Rust 时写入。
    fn exit_saved(&mut self, kind: ExitKind, length: u8, constant: Option<u64>) {
        self.leave_aliases();
        let point = if matches!(
            kind,
            ExitKind::Jump | ExitKind::Call | ExitKind::Return | ExitKind::Fallthrough
        ) {
            Pc::Target
        } else {
            Pc::Exit
        };
        if point == Pc::Exit {
            if matches!(kind, ExitKind::AtomicBegin | ExitKind::AtomicComplete) {
                // 续点属于本产物；跳转表衔接时 Rust 只能按宿主地址找回它。
                self.code.push_u32(0x1000_0011); // ADR X17, .
                self.store64(17, Frame::EXIT_CODE);
            }
            self.constant(17, kind.encode(length));
            self.store64(17, Frame::EXIT);
        }
        self.checkpoint_exit(point);
        if point == Pc::Exit
            && self.native.is_some()
            && let Some(door) = Self::gate_door(self.isa, kind)
        {
            dynasm!(self.code; .arch aarch64; ldr x17, [x28, door]; br x17);
        } else if point == Pc::Exit {
            let stop = self.stop;
            dynasm!(self.code; .arch aarch64; b =>stop);
        } else {
            self.native_exit(kind, length, constant);
        }
    }
}
