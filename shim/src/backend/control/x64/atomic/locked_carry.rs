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
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        self.x64_capture_carry()?;
        dynasm!(self.code; .arch aarch64; mov x22, x26);
        let right_value = self.read(right, 24)?;
        if right_value != 24 {
            dynasm!(self.code; .arch aarch64; mov x24, X(right_value));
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
        self.x64_locked_carry_aligned(instruction, kind, right, width, preserve)?;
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
            self.x64_locked_carry_value(kind, width);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.x64_atomic_store(width, 26, 23);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Carry {
                    kind,
                    right,
                    old: 25,
                },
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

    fn x64_locked_carry_aligned(
        &mut self,
        instruction: &Instruction,
        kind: CarryBinaryKind,
        right: Value,
        width: Width,
        preserve: u32,
    ) -> Result<(), CompileError> {
        if self.native_lse {
            self.x64_locked_carry_lse_operand(kind, width);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.x64_locked_rmw(Rmw::Add, width, 26, 25, 23);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Carry {
                    kind,
                    right,
                    old: 25,
                },
                X64AtomicOutcome::Always,
                width,
            );
            self.x64_atomic_fence(true);
            self.x64_locked_carry_value(kind, width);
            self.x64_atomic_reader_exit();
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        } else {
            let attempt = self.code.new_dynamic_label();
            let success = self.code.new_dynamic_label();
            // x16 在全部 STLXR 重试中保留旧 CF；x17 只保存本次 store status。
            dynasm!(self.code; .arch aarch64; mov x16, x22);
            self.code.dynamic_label(attempt);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            dynasm!(self.code; .arch aarch64; mov x22, x16);
            self.x64_exclusive_read(instruction, width, preserve, 25)?;
            self.x64_locked_carry_value(kind, width);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.x64_exclusive_store(width, 17, 26, 23);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Carry {
                    kind,
                    right,
                    old: 25,
                },
                X64AtomicOutcome::Store { status: 17 },
                width,
            );
            self.x64_atomic_fence(true);
            self.zero_condition(17, false, false, success);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            dynasm!(self.code; .arch aarch64; b =>attempt; =>success);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Carry {
                    kind,
                    right,
                    old: 25,
                },
                X64AtomicOutcome::Store { status: 17 },
                width,
            );
            self.x64_atomic_reader_exit();
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        }
        Ok(())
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
        self.constant(22, kind.flag_tag(width));
        dynasm!(self.code; .arch aarch64; lsl x17, x17, 6; orr x22, x22, x17);
        self.known_flags = None;
    }
}
