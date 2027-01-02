//! 内部跳转、条件分支和发布完整状态的冷出口。

mod calls;
mod condition;
mod native;
pub(in crate::backend) mod range;
mod x64;

pub(super) use calls::ReturnLabels;
pub(super) use condition::DeferredCondition;
pub(super) use native::{ColdExit, ExitTarget, NativeLabels, PendingTransfer, SlotLabels};
pub(super) use range::{BranchLayout, BranchSite};
pub(super) use x64::{AtomicResume, X87Fallback, X87SlowRun};

use super::{CompileError, Compiler};
use crate::{
    ir::*,
    recovery::{Binding, Layout, Location, Pc},
    source::Isa,
    state::Frame,
};
use dynasm::dynasm;
use dynasmrt::{DynasmApi, DynasmLabelApi};

/// 区域外条件转移的出口：条件成立时从原处转来，按当时的恢复状态在产物末尾发射。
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
        if self.isa.is_x86_family() && matches!(kind, ExitKind::Call | ExitKind::Return) {
            return Err(CompileError::Unsupported(
                "x86/x64 CALL/RET require explicit guest stack effects",
            ));
        }
        // A64 的 B.AL(14) / B.NV(15) 恒成立，按无条件分支处理，不发冷出口或死落空路径。
        let condition = condition.filter(|condition| !matches!(condition, Condition::A64(14 | 15)));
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
            && (self.isa != Isa::X64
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
            && kind == ExitKind::Jump
            && let Value::Immediate(target_pc) = target
            && (self.isa != Isa::X64
                || self
                    .x64_address_width
                    .expect("validated x64 target")
                    .is_canonical(target_pc))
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
        } else if self.isa.is_x86_family() && kind == ExitKind::Jump {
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
        if self.native.is_some()
            && matches!(
                (self.isa, kind),
                (
                    Isa::X64,
                    ExitKind::X64Breakpoint | ExitKind::Syscall | ExitKind::ExecutionCallbackReturn
                ) | (Isa::X86, ExitKind::X64Breakpoint)
                    | (
                        Isa::A64,
                        ExitKind::ExecutionEnter
                            | ExitKind::ExecutionReturn
                            | ExitKind::ExecutionCall
                            | ExitKind::ExecutionEnterPacked
                    )
            )
        {
            self.interwork_exit(kind, target, length)?;
            return Ok(());
        }
        let target = self.exit_target(kind, target)?;
        self.exit_saved(kind, length, target, None);
        Ok(())
    }

    /// 跨 ISA 原生互调统一经 `Frame.interwork` 首部 10 槽 4 字节分支表进入 `interwork.S`：
    /// - 单字节 INT3 查直接调用缓存（已折叠条目直接进 `INTERWORK_BRIDGE_DIRECT`）；
    /// - 带前缀 INT3（`length > 1`）直接进 `INTERWORK_LEAVE_BREAKPOINT`；
    /// - x64 SYSCALL 进 `INTERWORK_SYSCALL`（非 packed 且命中白名单直交 Sentry，否则纯汇编退回 A64）；
    /// - 映像 `Enter`/`Return`/`Call`/`CallbackReturn`/`EnterPacked` 与 `NativeCheck` 对应各槽。
    ///
    /// 转移前被打断时按 `instruction_pc` 重做本指令。
    fn interwork_exit(
        &mut self,
        kind: ExitKind,
        target: Value,
        length: u8,
    ) -> Result<(), CompileError> {
        let instruction_pc = self.active_pc;
        if self.isa == Isa::X64
            && kind == ExitKind::X64Breakpoint
            && length == 1
            && let Value::Immediate(next) = target
            && let Some(bridge) = self
                .reads
                .bridge()
                .filter(|bridge| bridge.pc == next.wrapping_sub(1))
        {
            self.emit_bridge_direct(instruction_pc, bridge);
            return Ok(());
        }
        self.leave_aliases();
        self.checkpoint_exit(instruction_pc);
        let offset = match (self.isa, kind, target) {
            (Isa::X64, ExitKind::X64Breakpoint, Value::Immediate(next)) if length == 1 => {
                self.guest_constant(23, next.wrapping_sub(1));
                Frame::INTERWORK_BRIDGE_CALL
            }
            (Isa::X64 | Isa::X86, ExitKind::X64Breakpoint, Value::Immediate(next)) => {
                self.guest_constant(23, next);
                self.constant(24, kind.encode(length));
                Frame::INTERWORK_LEAVE_BREAKPOINT
            }
            (Isa::X64, ExitKind::Syscall, Value::Immediate(next)) => {
                self.guest_constant(23, next);
                self.constant(24, kind.encode(length));
                Frame::INTERWORK_SYSCALL
            }
            (Isa::A64, ExitKind::ExecutionEnter, Value::GuestPc(pc)) => {
                self.guest_constant(16, pc);
                self.store64(16, Frame::PC);
                Frame::INTERWORK_ENTER
            }
            (Isa::A64, ExitKind::ExecutionReturn, Value::GuestPc(pc)) => {
                self.guest_constant(16, pc);
                self.store64(16, Frame::PC);
                Frame::INTERWORK_BRIDGE_RETURN
            }
            (Isa::A64, ExitKind::ExecutionCall, Value::GuestPc(pc)) => {
                self.guest_constant(16, pc);
                self.store64(16, Frame::PC);
                Frame::INTERWORK_CALLBACK_CALL
            }
            (Isa::A64, ExitKind::ExecutionEnterPacked, Value::GuestPc(pc)) => {
                self.guest_constant(16, pc);
                self.store64(16, Frame::PC);
                Frame::INTERWORK_ENTER_PACKED
            }
            (Isa::X64, ExitKind::ExecutionCallbackReturn, Value::GuestPc(pc)) => {
                self.guest_constant(16, pc);
                self.store64(16, Frame::PC);
                Frame::INTERWORK_CALLBACK_RETURN
            }
            _ => return Err(CompileError::Unsupported("execution interwork exit target")),
        };
        dynasm!(self.code; .arch aarch64; ldr x17, [x28, Frame::INTERWORK]);
        if offset != 0 {
            dynasm!(self.code; .arch aarch64; add x17, x17, offset);
        }
        dynasm!(self.code; .arch aarch64; br x17);
        Ok(())
    }

    /// 供折叠单字节 INT3 与穿透折叠的 x64 PLT `JMP [got]` 共用的 `INTERWORK_BRIDGE_DIRECT` 发射。
    pub(super) fn emit_bridge_direct(&mut self, checkpoint_pc: Pc, bridge: crate::source::Bridge) {
        self.leave_aliases();
        self.checkpoint_exit(checkpoint_pc);
        self.rebase_safe = false;
        self.literal(23, bridge.pc);
        self.literal(25, bridge.target);
        self.literal(26, bridge.continuation);
        if self.native.is_some()
            && bridge.target.is_multiple_of(4)
            && bridge.target >> crate::state::JumpLayout::GUEST_BITS == 0
        {
            let slot = self.raw_exit_slot(Isa::A64, bridge.target);
            dynasm!(self.code; .arch aarch64; ldr x24, =>slot);
        } else {
            dynasm!(self.code; .arch aarch64; mov x24, xzr);
        }
        dynasm!(self.code; .arch aarch64
            ; ldr x17, [x28, Frame::INTERWORK]
            ; add x17, x17, Frame::INTERWORK_BRIDGE_DIRECT
            ; br x17
        );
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

    fn exit_call(&mut self, length: u8, target: ExitTarget, call_next_pc: Option<u64>) {
        self.leave_aliases();
        self.checkpoint_exit(target.point());
        self.native_exit(ExitKind::Call, length, target, None, call_next_pc);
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
            self.native_exit(kind, length, target, pending, None);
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
        // 映像入口在提交前被打断时重试入口本身。
        self.checkpoint_exit(
            if matches!(
                kind,
                ExitKind::ExecutionEnter
                    | ExitKind::ExecutionReturn
                    | ExitKind::ExecutionSyscallRestart
                    | ExitKind::ExecutionSyscallResume
                    | ExitKind::ExecutionCall
                    | ExitKind::ExecutionCallbackReturn
                    | ExitKind::ExecutionEnterPacked
            ) {
                instruction_pc
            } else {
                Pc::Exit
            },
        );
        let stop = self.stop;
        dynasm!(self.code; .arch aarch64; b =>stop);
    }
}
