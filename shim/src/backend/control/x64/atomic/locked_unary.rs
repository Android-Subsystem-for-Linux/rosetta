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
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        if matches!(kind, UnaryKind::Inc | UnaryKind::Dec) {
            self.x64_capture_carry()?;
            dynasm!(self.code; .arch aarch64; mov x22, x26);
        }
        if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
            return Ok(());
        }
        dynasm!(self.code; .arch aarch64; mov x23, x16);
        self.x64_atomic_reader_enter(instruction, preserve);
        self.x64_atomic_fence(true);
        let unaligned = self.code.new_dynamic_label();
        let finish = self.code.new_dynamic_label();
        if width != Width::Byte {
            let mask = u64::from(width.bits() / 8 - 1);
            dynasm!(self.code; .arch aarch64; and x17, x23, mask);
            self.zero_condition(17, true, true, unaligned);
        }
        if self.native_lse {
            self.x64_locked_unary_lse(instruction, kind, width, preserve)?;
        } else {
            self.x64_locked_unary_exclusive(instruction, kind, width, preserve)?;
        }
        if width != Width::Byte {
            dynasm!(self.code; .arch aarch64; b =>finish; =>unaligned);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            let fallback = self.code.new_dynamic_label();
            self.x64_wide_rmw(instruction, width, true, fallback)?;
            dynasm!(self.code; .arch aarch64; b =>finish; =>fallback);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            self.x64_atomic_reader_exit();
            self.x64_atomic_writer_enter(instruction, preserve);
            dynasm!(self.code; .arch aarch64; mov x16, x23);
            self.x64_write_probe(instruction, width.bits() / 8, true);
            self.x64_atomic_read(instruction, width, preserve, 25)?;
            self.x64_locked_unary_value(kind, width, 22);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.x64_atomic_store(width, 26, 23);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Unary { kind, old: 25 },
                X64AtomicOutcome::Always,
                width,
            );
            self.x64_atomic_fence(true);
            self.x64_atomic_writer_exit();
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            self.code.dynamic_label(finish);
        }
        Ok(())
    }

    fn x64_locked_unary_lse(
        &mut self,
        instruction: &Instruction,
        kind: UnaryKind,
        width: Width,
        preserve: u32,
    ) -> Result<(), CompileError> {
        if kind == UnaryKind::Neg {
            self.x64_atomic_read(instruction, width, preserve, 25)?;
            dynasm!(self.code; .arch aarch64; mov x17, x25);
            let attempt = self.code.new_dynamic_label();
            let retry = self.code.new_dynamic_label();
            let done = self.code.new_dynamic_label();
            self.code.dynamic_label(attempt);
            self.x64_locked_unary_value(kind, width, 16);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.x64_cas(width, 25, 26, 23);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Unary { kind, old: 25 },
                X64AtomicOutcome::Compare {
                    actual: 25,
                    expected: 17,
                },
                width,
            );
            self.x64_atomic_fence(true);
            dynasm!(self.code; .arch aarch64; cmp x25, x17);
            self.conditional_branch(ConditionalBranch::Flags(1), retry);
            self.x64_atomic_reader_exit();
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            dynasm!(self.code; .arch aarch64; b =>done; =>retry);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            dynasm!(self.code; .arch aarch64; mov x17, x25; b =>attempt);
            self.code.dynamic_label(done);
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        } else {
            if matches!(kind, UnaryKind::Inc | UnaryKind::Dec) {
                dynasm!(self.code; .arch aarch64; mov x16, x22);
            }
            self.x64_locked_unary_lse_operand(kind, width);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            let rmw = if kind == UnaryKind::Not {
                Rmw::Xor
            } else {
                Rmw::Add
            };
            self.x64_locked_rmw(rmw, width, 26, 25, 23);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Unary { kind, old: 25 },
                X64AtomicOutcome::Always,
                width,
            );
            self.x64_atomic_fence(true);
            self.x64_locked_unary_value(kind, width, 16);
            self.x64_atomic_reader_exit();
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        }

        Ok(())
    }

    fn x64_locked_unary_exclusive(
        &mut self,
        instruction: &Instruction,
        kind: UnaryKind,
        width: Width,
        preserve: u32,
    ) -> Result<(), CompileError> {
        if matches!(kind, UnaryKind::Inc | UnaryKind::Dec) {
            dynasm!(self.code; .arch aarch64; mov x16, x22);
        }
        let attempt = self.code.new_dynamic_label();
        let success = self.code.new_dynamic_label();
        self.code.dynamic_label(attempt);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        self.x64_exclusive_read(instruction, width, preserve, 25)?;
        self.x64_locked_unary_value(kind, width, 16);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
        self.x64_exclusive_store(width, 17, 26, 23);
        self.x64_atomic_completion(
            instruction,
            X64AtomicKind::Unary { kind, old: 25 },
            X64AtomicOutcome::Store { status: 17 },
            width,
        );
        self.x64_atomic_fence(true);
        self.zero_condition(17, false, false, success);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        dynasm!(self.code; .arch aarch64; b =>attempt; =>success);
        self.x64_atomic_completion(
            instruction,
            X64AtomicKind::Unary { kind, old: 25 },
            X64AtomicOutcome::Store { status: 17 },
            width,
        );
        self.x64_atomic_reader_exit();
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);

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
                self.constant(22, Binary::Sub.flag_tag(width));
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
                self.constant(22, binary.flag_tag(width) | 0x20);
                dynasm!(self.code; .arch aarch64; lsl x17, x17, 6; orr x22, x22, x17);
            }
        }
        self.known_flags = None;
    }
}
