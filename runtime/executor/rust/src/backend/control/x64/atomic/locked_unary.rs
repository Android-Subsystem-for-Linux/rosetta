//! LOCK NOT/NEG/INC/DEC 的结果和标志提交。
use super::*;

impl Compiler {
    pub(in crate::backend) fn x64_locked_unary(
        &mut self,
        instruction: &Instruction,
        kind: UnaryKind,
        address: Address,
        width: Width,
    ) -> Result<(), CompileError> {
        let preserve = self.preserve_deferred_layout();
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        if matches!(kind, UnaryKind::Inc | UnaryKind::Dec) {
            self.x64_capture_carry()?;
            dynasm!(self.code; .arch aarch64; mov x22, x26);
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
        let atomic_kind = X64AtomicKind::Unary { kind, old: 25 };
        self.x64_atomic_dispatch(
            op,
            |this| {
                if this.native_lse {
                    this.x64_locked_unary_lse(op, kind, atomic_kind)?;
                } else {
                    if matches!(kind, UnaryKind::Inc | UnaryKind::Dec) {
                        dynasm!(this.code; .arch aarch64; mov x16, x22);
                    }
                    this.x64_atomic_llsc_loop(
                        op,
                        atomic_kind,
                        26,
                        |_| {},
                        |this| this.x64_locked_unary_value(kind, width, 16),
                    );
                    this.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                }
                Ok(())
            },
            |this, cross_4k| {
                this.x64_atomic_unaligned_fallback(
                    op,
                    atomic_kind,
                    26,
                    cross_4k,
                    |this| this.x64_locked_unary_value(kind, width, 22),
                    |this| {
                        this.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                        Ok(())
                    },
                )
            },
        )
    }

    fn x64_locked_unary_lse(
        &mut self,
        op: AtomicOp<'_>,
        kind: UnaryKind,
        atomic_kind: X64AtomicKind,
    ) -> Result<(), CompileError> {
        if kind == UnaryKind::Neg {
            self.x64_atomic_cas_loop(
                op,
                atomic_kind,
                |this| this.x64_locked_unary_value(kind, op.width, 16),
                |_| Ok(()),
            )?;
        } else {
            if matches!(kind, UnaryKind::Inc | UnaryKind::Dec) {
                dynasm!(self.code; .arch aarch64; mov x16, x22);
            }
            self.x64_locked_unary_lse_operand(kind, op.width);
            self.checkpoint(Pc::Guest(op.instruction.pc), op.preserve, true);
            let rmw = if kind == UnaryKind::Not {
                Rmw::Xor
            } else {
                Rmw::Add
            };
            self.x64_locked_rmw(rmw, op.width, 26, 25, 23);
            self.x64_atomic_completion(
                op.instruction,
                atomic_kind,
                X64AtomicOutcome::Always,
                op.width,
            );
            self.x64_atomic_fence(true);
            self.x64_locked_unary_value(kind, op.width, 16);
        }
        self.checkpoint(Pc::Guest(op.instruction.next_pc()), 0, false);
        Ok(())
    }

    fn x64_locked_unary_lse_operand(&mut self, kind: UnaryKind, width: Width) {
        let value = match kind {
            UnaryKind::Not | UnaryKind::Dec => width.mask(),
            UnaryKind::Inc => 1,
            UnaryKind::Neg => unreachable!("LOCK NEG uses CAS"),
        };
        self.constant(26, value);
    }

    fn x64_locked_unary_value(&mut self, kind: UnaryKind, width: Width, carry: u8) {
        match kind {
            UnaryKind::Not => {
                dynasm!(self.code; .arch aarch64; mvn x26, x25);
                if width != Width::Double {
                    let mask = width.mask();
                    dynasm!(self.code; .arch aarch64; and x26, x26, mask);
                }
            }
            UnaryKind::Neg => {
                dynasm!(self.code; .arch aarch64; mov x19, xzr; mov x20, x25);
                if width != Width::Double {
                    let mask = width.mask();
                    dynasm!(self.code; .arch aarch64; and x20, x20, mask);
                }
                dynasm!(self.code; .arch aarch64; neg x21, x20; mov x26, x21);
                if width != Width::Double {
                    let mask = width.mask();
                    dynasm!(self.code; .arch aarch64; and x21, x21, mask; and x26, x26, mask);
                }
                self.deferred_tag(Binary::Sub.flag_tag(width));
            }
            UnaryKind::Inc | UnaryKind::Dec => {
                dynasm!(self.code; .arch aarch64; mov x19, x25);
                if width != Width::Double {
                    let mask = width.mask();
                    dynasm!(self.code; .arch aarch64; and x19, x19, mask);
                }
                self.constant(20, 1);
                let binary = if kind == UnaryKind::Inc {
                    Binary::Add
                } else {
                    Binary::Sub
                };
                match binary {
                    Binary::Add => dynasm!(self.code; .arch aarch64; add x21, x19, x20),
                    Binary::Sub => dynasm!(self.code; .arch aarch64; sub x21, x19, x20),
                    _ => unreachable!("LOCK unary carry kind"),
                }
                dynasm!(self.code; .arch aarch64; mov x26, x21);
                if width != Width::Double {
                    let mask = width.mask();
                    dynasm!(self.code; .arch aarch64; and x21, x21, mask; and x26, x26, mask);
                }
                dynasm!(self.code; .arch aarch64; mov x17, X(carry));
                self.deferred_tag(binary.flag_tag(width) | 0x20);
                dynasm!(self.code; .arch aarch64; lsl x17, x17, 6; orr x22, x22, x17);
            }
        }
        self.known_flags = None;
    }
}
