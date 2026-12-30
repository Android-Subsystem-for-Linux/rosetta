//! x64 原子提交的共用访存原语与恢复记录；各指令族使用同一个 Compiler。
mod cmpxchg;
mod exclusive;
mod locked_binary;
mod locked_carry;
mod locked_unary;
mod resume;
pub(in crate::backend) use resume::AtomicResume;
mod wide;
mod xadd;
mod xchg;

use super::*;
use crate::backend::control::range::ConditionalBranch;
use crate::recovery::{X64AtomicCompletion, X64AtomicKind, X64AtomicOutcome};
use crate::state::NativeControl;

#[derive(Clone, Copy)]
pub(super) struct AtomicOp<'a> {
    pub(super) instruction: &'a Instruction,
    pub(super) width: Width,
    pub(super) locked: bool,
    pub(super) preserve: u32,
}

impl Compiler {
    pub(super) fn x64_atomic_dispatch(
        &mut self,
        op: AtomicOp<'_>,
        mut emit_aligned: impl FnMut(&mut Self) -> Result<(), CompileError>,
        mut emit_unaligned: impl FnMut(&mut Self, bool) -> Result<(), CompileError>,
    ) -> Result<(), CompileError> {
        self.x64_atomic_fence(op.locked);
        let bytes = op.width.bits() / 8;
        let soft_mmu = self.is_soft_mmu(op.instruction.pc);
        let cross_4k = (soft_mmu && bytes > 1).then(|| self.code.new_dynamic_label());
        if soft_mmu {
            let fault_point = self.make_point(Pc::Guest(op.instruction.pc), op.preserve, true);
            dynasm!(self.code; .arch aarch64; mov x16, x23);
            self.emit_soft_mmu_translate(
                bytes,
                crate::backend::memory::SoftMmuAccess::Write,
                cross_4k,
                fault_point,
                false,
            );
            dynasm!(self.code; .arch aarch64; mov x23, x16);
        }
        let unaligned = self.code.new_dynamic_label();
        let finish = self.code.new_dynamic_label();
        if op.width != Width::Byte {
            let mask = u64::from(bytes - 1);
            dynasm!(self.code; .arch aarch64; and x17, x23, mask);
            self.zero_condition(17, true, true, unaligned);
        }
        emit_aligned(self)?;
        if op.width != Width::Byte {
            dynasm!(self.code; .arch aarch64; b =>finish; =>unaligned);
            self.checkpoint(Pc::Guest(op.instruction.pc), op.preserve, false);
            emit_unaligned(self, false)?;
            if let Some(cross) = cross_4k {
                dynasm!(self.code; .arch aarch64; b =>finish; =>cross);
                self.checkpoint(Pc::Guest(op.instruction.pc), op.preserve, false);
                emit_unaligned(self, true)?;
            }
            self.code.dynamic_label(finish);
        }
        Ok(())
    }

    pub(super) fn x64_atomic_unaligned_fallback(
        &mut self,
        op: AtomicOp<'_>,
        kind: X64AtomicKind,
        store_reg: u8,
        cross_4k: bool,
        mut compute: impl FnMut(&mut Self),
        mut post_store: impl FnMut(&mut Self) -> Result<(), CompileError>,
    ) -> Result<(), CompileError> {
        if cross_4k {
            // 跨 4 KiB 原子操作：x23 为原始 guest_ea，经 AtomicBegin 串行化后走 Soft-MMU 读写。
            self.x64_atomic_begin_exclusive(op.instruction, op.preserve)?;
            dynasm!(self.code; .arch aarch64; dmb ish; mov x16, x23);
            self.x64_soft_mmu_load_ea(
                op.instruction,
                op.width,
                25,
                op.preserve,
                Pc::Guest(op.instruction.pc),
                op.preserve,
            );
            dynasm!(self.code; .arch aarch64; dmb ish);
            compute(self);
            let completion_layout = self.layout(Layout {
                complete_atomic: Some(Box::new(X64AtomicCompletion {
                    pc: op.instruction.pc,
                    next_pc: op.instruction.next_pc_for(self.isa),
                    kind,
                    outcome: X64AtomicOutcome::Always,
                    width: op.width,
                })),
                ..Layout::default()
            });
            dynasm!(self.code; .arch aarch64; mov x16, x23);
            self.x64_soft_mmu_store_ea(
                op.instruction,
                op.width,
                store_reg,
                op.preserve,
                Pc::Guest(op.instruction.next_pc()),
                completion_layout,
            );
            self.x64_atomic_fence(op.locked);
            return post_store(self);
        }
        let fallback = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.x64_wide_rmw(op.instruction, op.width, op.locked, fallback)?;
        dynasm!(self.code; .arch aarch64; b =>done; =>fallback);
        self.checkpoint(Pc::Guest(op.instruction.pc), op.preserve, false);

        self.x64_atomic_begin_exclusive(op.instruction, op.preserve)?;
        dynasm!(self.code; .arch aarch64; mov x16, x23);
        self.x64_write_probe(op.instruction, op.width.bits() / 8, true);
        self.x64_atomic_read(op.instruction, op.width, op.preserve, 25);
        compute(self);
        self.checkpoint(Pc::Guest(op.instruction.pc), op.preserve, true);
        // 已知非对齐且已有独占序列与屏障保护，直接发普通 STR 避免必发 BUS_ADRALN。
        self.emit_plain_store(op.width, store_reg, 23);
        self.x64_atomic_completion(op.instruction, kind, X64AtomicOutcome::Always, op.width);
        self.x64_atomic_fence(op.locked);

        post_store(self)?;
        self.code.dynamic_label(done);
        Ok(())
    }

    pub(super) fn x64_atomic_llsc_loop(
        &mut self,
        op: AtomicOp<'_>,
        kind: X64AtomicKind,
        store_reg: u8,
        mut pre_read: impl FnMut(&mut Self),
        mut compute: impl FnMut(&mut Self),
    ) {
        let attempt = self.code.new_dynamic_label();
        let success = self.code.new_dynamic_label();
        self.code.dynamic_label(attempt);
        self.checkpoint(Pc::Guest(op.instruction.pc), op.preserve, false);
        pre_read(self);
        self.x64_exclusive_read(op.instruction, op.width, op.preserve, 25);
        compute(self);
        self.checkpoint(Pc::Guest(op.instruction.pc), op.preserve, true);
        self.x64_exclusive_store(op.width, 17, store_reg, 23);
        self.x64_atomic_completion(
            op.instruction,
            kind,
            X64AtomicOutcome::Store { status: 17 },
            op.width,
        );
        self.x64_atomic_fence(op.locked);
        self.zero_condition(17, false, false, success);
        self.checkpoint(Pc::Guest(op.instruction.pc), op.preserve, false);
        dynasm!(self.code; .arch aarch64; b =>attempt; =>success);
        self.x64_atomic_completion(
            op.instruction,
            kind,
            X64AtomicOutcome::Store { status: 17 },
            op.width,
        );
    }

    pub(super) fn x64_atomic_cas_loop(
        &mut self,
        op: AtomicOp<'_>,
        kind: X64AtomicKind,
        mut compute: impl FnMut(&mut Self),
        mut on_success: impl FnMut(&mut Self) -> Result<(), CompileError>,
    ) -> Result<(), CompileError> {
        self.x64_atomic_read(op.instruction, op.width, op.preserve, 25);
        dynasm!(self.code; .arch aarch64; mov x17, x25);
        let attempt = self.code.new_dynamic_label();
        let retry = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.code.dynamic_label(attempt);
        compute(self);
        self.checkpoint(Pc::Guest(op.instruction.pc), op.preserve, true);
        self.x64_cas(op.width, 25, 26, 23);
        self.x64_atomic_completion(
            op.instruction,
            kind,
            X64AtomicOutcome::Compare {
                actual: 25,
                expected: 17,
            },
            op.width,
        );
        self.x64_atomic_fence(op.locked);
        dynasm!(self.code; .arch aarch64; cmp x25, x17);
        self.conditional_branch(ConditionalBranch::Flags(1), retry);

        on_success(self)?;
        self.checkpoint(Pc::Guest(op.instruction.next_pc()), 0, false);
        dynasm!(self.code; .arch aarch64; b =>done; =>retry);
        self.checkpoint(Pc::Guest(op.instruction.pc), op.preserve, false);
        dynasm!(self.code; .arch aarch64; mov x17, x25; b =>attempt);
        self.code.dynamic_label(done);
        Ok(())
    }

    pub(super) fn x64_atomic_fence(&mut self, locked: bool) {
        if locked {
            dynasm!(self.code; .arch aarch64; dmb ish);
        }
    }

    pub(super) fn x64_atomic_completion(
        &mut self,
        instruction: &Instruction,
        kind: X64AtomicKind,
        outcome: X64AtomicOutcome,
        width: Width,
    ) {
        let layout = self.layout(Layout {
            complete_atomic: Some(Box::new(X64AtomicCompletion {
                pc: instruction.pc,
                next_pc: instruction.next_pc_for(self.isa),
                kind,
                outcome,
                width,
            })),
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
    }

    fn x64_atomic_insert(&mut self, destination: u8, source: u8, width: Width, shift: u32) {
        match (width, shift) {
            (Width::Byte | Width::Half, 0) | (Width::Byte, 8) => {
                dynasm!(self.code; .arch aarch64;
                    bfi X(destination), X(source), shift, u32::from(width.bits())
                );
            }
            (Width::Word, 0) => dynasm!(self.code; .arch aarch64; mov W(destination), W(source)),
            (Width::Double, 0) if destination != source => {
                dynasm!(self.code; .arch aarch64; mov X(destination), X(source));
            }
            (Width::Double, 0) => {}
            _ => unreachable!("validated x64 atomic register width and shift"),
        }
    }

    pub(super) fn x64_atomic_read(
        &mut self,
        instruction: &Instruction,
        width: Width,
        preserve: u32,
        destination: u8,
    ) {
        dynasm!(self.code; .arch aarch64; dmb ish);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
        // 两侧已有 DMB ISH 且可供非对齐原子回退复用，直接发普通 LDR。
        self.emit_plain_load(width, destination, 23);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        dynasm!(self.code; .arch aarch64; dmb ish);
    }

    pub(super) fn x64_exclusive_read(
        &mut self,
        instruction: &Instruction,
        width: Width,
        preserve: u32,
        destination: u8,
    ) {
        self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
        self.emit_ldxr(width, true, 23, destination);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
    }

    pub(super) fn x64_locked_rmw(
        &mut self,
        kind: Rmw,
        width: Width,
        source: u8,
        destination: u8,
        base: u8,
    ) {
        self.emit_ldop(kind, width, true, true, source, base, destination);
    }

    pub(super) fn x64_cas(&mut self, width: Width, expected: u8, desired: u8, base: u8) {
        self.emit_cas(width, true, true, expected, base, desired);
    }

    pub(super) fn x64_exclusive_store(&mut self, width: Width, status: u8, data: u8, base: u8) {
        self.emit_stxr(width, true, status, base, data);
    }
}
