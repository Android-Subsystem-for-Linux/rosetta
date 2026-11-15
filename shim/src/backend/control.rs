//! 内部跳转、条件分支和发布完整状态的冷出口。

mod calls;
mod condition;
mod native;
mod range;
mod x64;

pub(super) use calls::ReturnLabels;
pub(super) use condition::DeferredCondition;
pub(super) use native::{ColdExit, ExitTarget, NativeLabels, PendingTransfer, SlotLabels};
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

/// x64 区域外条件转移的出口：条件成立时从原处转来，按当时的恢复状态在产物末尾发射。
pub(super) struct FarExit {
    label: dynasmrt::DynamicLabel,
    point: super::ActivePoint,
    base: (Layout, u32),
    target: u64,
    length: u8,
}

impl Compiler {
    pub(super) fn finish_far_exits(&mut self) -> Result<(), CompileError> {
        let base = (self.recovery_base.clone(), self.recovery_base_id);
        for exit in std::mem::take(&mut self.far_exits) {
            (self.recovery_base, self.recovery_base_id) = exit.base;
            self.restore_point(exit.point);
            self.code.dynamic_label(exit.label);
            self.exit(ExitKind::Jump, Value::Immediate(exit.target), exit.length)?;
        }
        (self.recovery_base, self.recovery_base_id) = base;
        Ok(())
    }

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
        if let Some(condition) = condition
            && self.isa == Isa::X64
            && kind == ExitKind::Jump
            && let Value::Immediate(target_pc) = target
            && self
                .x64_address_width
                .expect("validated x64 target")
                .is_canonical(target_pc)
        {
            // 区域外的条件转移放到产物末尾：不转移的路径直接落到下一条指令。
            let label = self.code.new_dynamic_label();
            self.condition(condition, label)?;
            self.far_exits.push(FarExit {
                label,
                point: self.active_point(),
                base: (self.recovery_base.clone(), self.recovery_base_id),
                target: target_pc,
                length: instruction.length,
            });
            return Ok(());
        }
        let fallthrough = self.code.new_dynamic_label();
        if let Some(condition) = condition {
            let taken = self.code.new_dynamic_label();
            self.condition(condition, taken)?;
            dynasm!(self.code; .arch aarch64; b =>fallthrough; =>taken);
        }
        if kind == ExitKind::Call {
            // BLR X30 的目标在写 LR 后就不在寄存器里了。
            let target = match self.exit_target(kind, target)? {
                ExitTarget::Register(30) => {
                    self.store64(30, Frame::PC);
                    ExitTarget::Frame
                }
                target => target,
            };
            let layout = self.layout(Layout {
                bindings: vec![Binding {
                    register: Register::Gpr(30),
                    location: Location::GuestPc(instruction.next_pc()),
                }],
                complete_binary: None,
                ..Layout::default()
            });
            self.checkpoint(target.point(), layout, false);
            self.guest_constant(30, instruction.next_pc());
            self.exit_saved(kind, instruction.length, target, None);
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
        let target = self.exit_target(kind, target)?;
        self.exit_saved(kind, length, target, None);
        Ok(())
    }

    /// 可衔接出口的常数、不受出口代码改写的 guest GPR 与保留寄存器（出口前别名写回
    /// 原位）直接留给查表；其余目标先写入 Frame.pc。
    fn exit_target(&mut self, kind: ExitKind, target: Value) -> Result<ExitTarget, CompileError> {
        let chainable = Self::chainable(kind);
        if let Value::Immediate(value) | Value::GuestPc(value) = target {
            if chainable {
                return Ok(ExitTarget::Constant(value));
            }
            self.guest_constant(16, value);
            self.store64(16, Frame::PC);
            return Ok(ExitTarget::Frame);
        }
        if chainable
            && self.isa == Isa::A64
            && let Value::Register(Register::Gpr(index)) = target
            && index < 31
            && Self::reserved(index)
        {
            return Ok(ExitTarget::Home(index));
        }
        let register = self.read(target, 16)?;
        if chainable
            && target == Value::Register(Register::Gpr(register))
            && !Self::reserved(register)
            && !self.aliases.occupied(register)
        {
            return Ok(ExitTarget::Register(register));
        }
        self.store64(register, Frame::PC);
        Ok(ExitTarget::Frame)
    }

    /// ISA 切换出口在原生调用内经 Frame 中的入口切换，见 runtime::gate：映像的 enter
    /// 与 x64 syscall 走通用 gate；INT3 先尝试 bridge 直接调用，映像的返回点恢复 x64。
    const fn gate_door(isa: Isa, kind: ExitKind) -> Option<u32> {
        match (isa, kind) {
            (Isa::A64, ExitKind::ExecutionEnter) | (Isa::X64, ExitKind::Syscall) => {
                Some(Frame::GATE)
            }
            (Isa::X64, ExitKind::X64Breakpoint) | (Isa::A64, ExitKind::ExecutionReturn) => {
                Some(Frame::BRIDGE)
            }
            _ => None,
        }
    }

    /// 可衔接出口按 [`ExitTarget`] 查表，目标已提交时按 Pc::Target 系列恢复；其余出口的
    /// 目标已在 Frame.pc，出口类型只在回 Rust 时写入。
    fn exit_saved(
        &mut self,
        kind: ExitKind,
        length: u8,
        target: ExitTarget,
        pending: Option<PendingTransfer>,
    ) {
        let instruction_pc = self.active_pc;
        self.leave_aliases();
        if Self::chainable(kind) {
            self.checkpoint_exit(pending.map_or(target.point(), |pending| Pc::Guest(pending.pc)));
            self.native_exit(kind, length, target, pending);
            return;
        }
        debug_assert_eq!(target, ExitTarget::Frame);
        if matches!(kind, ExitKind::AtomicBegin | ExitKind::AtomicComplete) {
            // 续点属于本产物；跳转表衔接时 Rust 只能按宿主地址找回它。
            self.code.push_u32(0x1000_0011); // ADR X17, .
            self.store64(17, Frame::EXIT_CODE);
        }
        self.constant(17, kind.encode(length));
        self.store64(17, Frame::EXIT);
        // 映像入口在 gate 提交前被打断时重试入口本身；Frame.pc 已是调用方续点（LR），
        // 按出口恢复会跳过这次调用。
        self.checkpoint_exit(
            if matches!(kind, ExitKind::ExecutionEnter | ExitKind::ExecutionReturn) {
                instruction_pc
            } else {
                Pc::Exit
            },
        );
        if self.native.is_some()
            && let Some(door) = Self::gate_door(self.isa, kind)
        {
            dynasm!(self.code; .arch aarch64; ldr x17, [x28, door]; br x17);
        } else {
            let stop = self.stop;
            dynasm!(self.code; .arch aarch64; b =>stop);
        }
    }
}
