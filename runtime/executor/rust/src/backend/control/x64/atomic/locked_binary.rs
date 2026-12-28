//! LOCK 二元整数运算的 LSE/LLSC 与结果记录。
use super::*;

impl Compiler {
    pub(in crate::backend) fn x64_locked_binary(
        &mut self,
        instruction: &Instruction,
        kind: Binary,
        address: Address,
        right: Value,
        width: Width,
    ) -> Result<(), CompileError> {
        let preserve = self.preserve_deferred_layout();
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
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
        let atomic_kind = X64AtomicKind::Binary {
            kind,
            right,
            old: 25,
        };
        self.x64_atomic_dispatch(
            op,
            |this| {
                this.x64_locked_binary_aligned(op, kind, atomic_kind);
                Ok(())
            },
            |this, cross_4k| {
                this.x64_atomic_unaligned_fallback(
                    op,
                    atomic_kind,
                    26,
                    cross_4k,
                    |this| this.x64_locked_binary_value(kind, width),
                    |this| {
                        this.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                        Ok(())
                    },
                )
            },
        )
    }

    fn x64_locked_binary_aligned(
        &mut self,
        op: AtomicOp<'_>,
        kind: Binary,
        atomic_kind: X64AtomicKind,
    ) {
        if self.native_lse {
            self.x64_locked_lse_operand(kind, op.width);
            self.checkpoint(Pc::Guest(op.instruction.pc), op.preserve, true);
            let rmw = match kind {
                Binary::And => Rmw::Clear,
                Binary::Or => Rmw::Set,
                Binary::Xor => Rmw::Xor,
                Binary::Add | Binary::Sub => Rmw::Add,
            };
            self.x64_locked_rmw(rmw, op.width, 26, 25, 23);
            self.x64_atomic_completion(
                op.instruction,
                atomic_kind,
                X64AtomicOutcome::Always,
                op.width,
            );
            self.x64_atomic_fence(true);
            self.x64_locked_binary_value(kind, op.width);
        } else {
            self.x64_atomic_llsc_loop(
                op,
                atomic_kind,
                26,
                |_| {},
                |this| this.x64_locked_binary_value(kind, op.width),
            );
        }
        self.checkpoint(Pc::Guest(op.instruction.next_pc()), 0, false);
    }

    fn x64_locked_lse_operand(&mut self, kind: Binary, width: Width) {
        match kind {
            Binary::And => dynasm!(self.code; .arch aarch64; mvn x26, x24),
            Binary::Sub => dynasm!(self.code; .arch aarch64; mov x26, x24; neg x26, x26),
            _ => dynasm!(self.code; .arch aarch64; mov x26, x24),
        }
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x26, x26, mask);
        }
    }

    fn x64_locked_binary_value(&mut self, kind: Binary, width: Width) {
        dynasm!(self.code; .arch aarch64; mov x19, x25; mov x20, x24);
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x19, x19, mask; and x20, x20, mask);
        }
        match kind {
            Binary::Add => dynasm!(self.code; .arch aarch64; add x21, x19, x20),
            Binary::Sub => dynasm!(self.code; .arch aarch64; sub x21, x19, x20),
            Binary::And => dynasm!(self.code; .arch aarch64; and x21, x19, x20),
            Binary::Or => dynasm!(self.code; .arch aarch64; orr x21, x19, x20),
            Binary::Xor => dynasm!(self.code; .arch aarch64; eor x21, x19, x20),
        }
        dynasm!(self.code; .arch aarch64; mov x26, x21);
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x21, x21, mask; and x26, x26, mask);
        }
        self.deferred_tag(kind.flag_tag(width));
        self.known_flags = None;
    }
}
