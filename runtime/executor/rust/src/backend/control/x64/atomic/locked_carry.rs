//! LOCK ADC/SBB 的旧进位捕获与结果提交。
use super::*;

impl Compiler {
    pub(in crate::backend) fn x64_locked_carry(
        &mut self,
        instruction: &Instruction,
        kind: CarryBinaryKind,
        address: Address,
        right: Value,
        width: Width,
    ) -> Result<(), CompileError> {
        let preserve = self.preserve_deferred_layout();
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        self.x64_capture_carry()?;
        dynasm!(self.code; .arch aarch64; mov x22, x26);
        let right_value = self.read(right, 24)?;
        if right_value != 24 {
            dynasm!(self.code; .arch aarch64; mov x24, X(right_value));
        }
        if self.is_soft_mmu(instruction.pc) {
            if !self.x64_guest_address(instruction, address, u16::from(width.bits() / 8))? {
                return Ok(());
            }
        } else if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
            return Ok(());
        }
        dynasm!(self.code; .arch aarch64; mov x23, x16);

        let op = AtomicOp {
            instruction,
            width,
            locked: true,
            preserve,
        };
        let atomic_kind = X64AtomicKind::Carry {
            kind,
            right,
            old: 25,
        };
        self.x64_atomic_dispatch(
            op,
            |this| {
                this.x64_locked_carry_aligned(op, kind, atomic_kind);
                Ok(())
            },
            |this, cross_4k| {
                this.x64_atomic_unaligned_fallback(
                    op,
                    atomic_kind,
                    26,
                    cross_4k,
                    |this| this.x64_locked_carry_value(kind, width),
                    |this| {
                        this.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                        Ok(())
                    },
                )
            },
        )
    }

    fn x64_locked_carry_aligned(
        &mut self,
        op: AtomicOp<'_>,
        kind: CarryBinaryKind,
        atomic_kind: X64AtomicKind,
    ) {
        if self.native_lse {
            self.x64_locked_carry_lse_operand(kind, op.width);
            self.checkpoint(Pc::Guest(op.instruction.pc), op.preserve, true);
            self.x64_locked_rmw(Rmw::Add, op.width, 26, 25, 23);
            self.x64_atomic_completion(
                op.instruction,
                atomic_kind,
                X64AtomicOutcome::Always,
                op.width,
            );
            self.x64_atomic_fence(true);
            self.x64_locked_carry_value(kind, op.width);
        } else {
            // x16 在全部 STLXR 重试中保留旧 CF；x17 只保存本次 store status。
            dynasm!(self.code; .arch aarch64; mov x16, x22);
            self.x64_atomic_llsc_loop(
                op,
                atomic_kind,
                26,
                |this| dynasm!(this.code; .arch aarch64; mov x22, x16),
                |this| this.x64_locked_carry_value(kind, op.width),
            );
        }
        self.checkpoint(Pc::Guest(op.instruction.next_pc()), 0, false);
    }

    fn x64_locked_carry_lse_operand(&mut self, kind: CarryBinaryKind, width: Width) {
        match kind {
            CarryBinaryKind::Add => {
                dynasm!(self.code; .arch aarch64; mov x26, x24; add x26, x26, x22)
            }
            CarryBinaryKind::Subtract => {
                dynasm!(self.code; .arch aarch64; mov x26, x24; neg x26, x26; sub x26, x26, x22)
            }
        }
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x26, x26, mask);
        }
    }

    fn x64_locked_carry_value(&mut self, kind: CarryBinaryKind, width: Width) {
        dynasm!(self.code; .arch aarch64; mov x19, x25; mov x20, x24);
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x19, x19, mask; and x20, x20, mask);
        }
        match kind {
            CarryBinaryKind::Add => {
                dynasm!(self.code; .arch aarch64; add x21, x19, x20; add x21, x21, x22)
            }
            CarryBinaryKind::Subtract => {
                dynasm!(self.code; .arch aarch64; sub x21, x19, x20; sub x21, x21, x22)
            }
        }
        dynasm!(self.code; .arch aarch64; mov x26, x21);
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x21, x21, mask; and x26, x26, mask);
        }
        dynasm!(self.code; .arch aarch64; mov x17, x22);
        self.deferred_tag(kind.flag_tag(width));
        dynasm!(self.code; .arch aarch64; lsl x17, x17, 6; orr x22, x22, x17);
        self.known_flags = None;
    }
}
