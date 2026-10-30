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
use dynasmrt::DynasmLabelApi;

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
            self.exit_saved(kind, instruction.length);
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
        if let ExitKind::CacheInvalidate { address } = kind
            && (self.isa != Isa::A64
                || !matches!(address, Register::Gpr(0..=30) | Register::Zero)
                || length != 4)
        {
            return Err(CompileError::Unsupported("IC IVAU exit operand"));
        }
        let target = match target {
            Value::Immediate(value) => {
                self.guest_constant(16, value);
                16
            }
            target => self.read(target, 16)?,
        };
        self.store64(target, Frame::PC);
        self.exit_saved(kind, length);
        Ok(())
    }

    fn exit_saved(&mut self, kind: ExitKind, length: u8) {
        self.constant(17, kind.encode(length));
        self.store64(17, Frame::EXIT);
        self.leave_aliases();
        self.checkpoint(Pc::Exit, 0, false);
        self.native_exit(kind);
    }
}
