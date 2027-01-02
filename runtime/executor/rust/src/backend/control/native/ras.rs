//! x86/x64 硬件 RSB 配对的 `CALL`/`RET` 返回地址栈（RAS）代码生成。
//!
//! `CALL`（直接 `BL` 与间接 `BLR x17`）在提交压栈后把 `(next_pc, &ret_pad)` 压入
//! 线程私有 32 项环槽；`RET` 先比对栈顶，命中则执行 ARM64 `RET`（弹出 CPU 硬件 RSB）
//! 落入紧随 `BL`/`BLR` 之后的 `.Lret_pad`。`.Lret_pad` 始终是受 `Arena` 跟踪的
//! `ExitSlotKind::Branch`，SMC 撤销 `next_pc` 时原地改回离场桩，且 `LookupCache::forget`
//! 会清空全部活跃线程的环槽。
use super::{ExitTarget, PendingTransfer};
use crate::{
    backend::Compiler,
    ir::ExitKind,
    recovery::Pc,
    state::{Frame, JumpLayout},
};
use dynasm::dynasm;
use dynasmrt::{DynamicLabel, DynasmApi, DynasmLabelApi};

impl Compiler {
    /// x86/x64 `CALL` 压栈后向线程私有 32 项返回地址栈写入 `(next_pc, &ret_pad)`。
    /// 调用方须保证 `x17` 持有规范 `next_pc`（`< 2^GUEST_BITS`）；仅使用 `x16/x17/x24`，
    /// 不改写 `x30`、guest GPR、延迟标志寄存器（`x19..x22`）、间接目标（`x23`）与 NZCV。
    pub(super) fn emit_ras_push(&mut self, ret_pad: DynamicLabel) {
        self.load64(16, Frame::CALL_STACK);
        self.load64(24, Frame::CALL_STACK_TOP);
        dynasm!(self.code; .arch aarch64
            ; add x24, x24, 16
            ; and x24, x24, 0x1f0
        );
        self.store64(24, Frame::CALL_STACK_TOP);
        dynasm!(self.code; .arch aarch64
            ; add x16, x16, x24
            ; adr x24, =>ret_pad
            ; stp x17, x24, [x16]
        );
    }

    /// `BL`/`BLR` 紧随的返回垫：硬件 `RET` 预测命中后落入此处，经受跟踪的
    /// `ExitSlotKind::Branch` 跳往 `next_pc`；SMC 撤销 `next_pc` 时原地改回离场桩。
    pub(super) fn emit_ras_ret_pad(&mut self, ret_pad: DynamicLabel, next_pc: u64) {
        self.code.dynamic_label(ret_pad);
        self.checkpoint_raw(Pc::TargetConstant(next_pc), 0, false);
        self.emit_branch_exit(next_pc, ExitKind::Fallthrough, 0);
    }

    pub(super) fn emit_ras_direct_call(&mut self, pc: u64, length: u8, next_pc: u64) {
        let ret_pad = self.code.new_dynamic_label();
        self.emit_ras_push(ret_pad);
        self.emit_call_exit(pc, ExitKind::Call, length);
        self.emit_ras_ret_pad(ret_pad, next_pc);
    }

    pub(super) fn emit_ras_indirect_call(&mut self, target: ExitTarget, length: u8, next_pc: u64) {
        let ret_pad = self.code.new_dynamic_label();
        let walk = self.code.new_dynamic_label();
        self.emit_ras_push(ret_pad);
        self.cached_exit(
            walk,
            target,
            None,
            ExitKind::Call,
            length,
            Some((ret_pad, next_pc)),
        );
    }

    /// x86/x64 `RET` 快路径：比对返回地址栈顶 `(expected_guest_pc, host_ret_pad)`；
    /// 命中时回退栈顶、提交弹栈并执行 `RET`（弹出 ARM64 硬件 RSB），失配落回 `LookupCache`。
    pub(super) fn emit_ras_return(&mut self, target: ExitTarget, pending: PendingTransfer) {
        let ExitTarget::Register(register) = target else {
            return;
        };
        let lookup_cache = self.code.new_dynamic_label();
        self.load64(16, Frame::CALL_STACK);
        self.load64(17, Frame::CALL_STACK_TOP);
        dynasm!(self.code; .arch aarch64
            ; add x16, x16, x17
            ; ldp x16, x30, [x16]
            ; eor x16, x16, X(register)
        );
        if self.isa == crate::source::Isa::X64 {
            // x64 须额外排除 >= 2^GUEST_BITS 的非规范/高半区返回地址，避免与空槽哨兵 (1<<63) 误配。
            dynasm!(self.code; .arch aarch64
                ; orr x16, x16, X(register), lsr JumpLayout::GUEST_BITS
            );
        }
        dynasm!(self.code; .arch aarch64
            ; cbnz x16, =>lookup_cache
            ; sub x17, x17, 16
            ; and x17, x17, 0x1f0
        );
        self.store64(17, Frame::CALL_STACK_TOP);
        self.commit_transfer(target, pending);
        dynasm!(self.code; .arch aarch64; ret; =>lookup_cache);
        // 失配路径尚未提交弹栈，须把恢复点还原回 `RET` 提交前的 `pending.pc`。
        self.checkpoint_raw(Pc::Guest(pending.pc), 0, false);
    }
}
