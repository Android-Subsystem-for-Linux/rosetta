//! POPCNT/LZCNT/TZCNT/BSF/BSR：独立零输入语义与按需标志。
use super::*;

impl Compiler {
    pub(in crate::backend) fn x64_bit_count(
        &mut self,
        instruction: &Instruction,
        kind: BitCountKind,
        destination: Register,
        source: Operand,
        width: Width,
    ) -> Result<(), CompileError> {
        if width == Width::Byte {
            return Err(CompileError::Unsupported("x64 bit count width"));
        }
        let preserve = self.preserve_deferred_layout();
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        if !self.x64_bit_count_source(instruction, source, width, preserve)? {
            return Ok(());
        }
        self.x64_bit_count_value(kind, width);
        dynasm!(self.code; .arch aarch64; mov x20, xzr);
        self.deferred_tag(kind.flag_tag(width));
        self.known_flags = None;
        let done = self.code.new_dynamic_label();
        if matches!(kind, BitCountKind::ScanForward | BitCountKind::ScanBackward) {
            // 零源保留目的；跳转以前仍按未提交恢复，不能把 x21 当作目的。
            self.zero_condition(19, true, false, done);
        }
        self.x64_commit(instruction, &[(destination, 21, width)])?;
        self.code.dynamic_label(done);
        Ok(())
    }

    fn x64_bit_count_source(
        &mut self,
        instruction: &Instruction,
        source: Operand,
        width: Width,
        preserve: u32,
    ) -> Result<bool, CompileError> {
        match source {
            Operand::Value(value) => {
                let source = self.read(value, 19)?;
                if source != 19 {
                    dynasm!(self.code; .arch aarch64; mov x19, X(source));
                }
            }
            Operand::Memory(address) => {
                if self.is_soft_mmu(instruction.pc) {
                    if !self.x64_guest_address(instruction, address, u16::from(width.bits() / 8))? {
                        return Ok(false);
                    }
                    self.x64_soft_mmu_load_ea(
                        instruction,
                        width,
                        19,
                        preserve,
                        Pc::Guest(instruction.pc),
                        preserve,
                    );
                } else {
                    if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
                        return Ok(false);
                    }
                    self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                    self.emit_load(width, 19, 16);
                    self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                }
            }
        }
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x19, x19, mask);
        }
        Ok(true)
    }

    fn x64_bit_count_value(&mut self, kind: BitCountKind, width: Width) {
        match kind {
            BitCountKind::Popcount => self.x64_popcount(),
            BitCountKind::LeadingZero => match width {
                Width::Half => dynasm!(self.code; .arch aarch64; clz w21, w19; sub w21, w21, 16),
                Width::Word => dynasm!(self.code; .arch aarch64; clz w21, w19),
                Width::Double => dynasm!(self.code; .arch aarch64; clz x21, x19),
                Width::Byte => unreachable!(),
            },
            BitCountKind::TrailingZero | BitCountKind::ScanForward => {
                let nonzero = self.code.new_dynamic_label();
                let done = self.code.new_dynamic_label();
                self.zero_condition(19, true, true, nonzero);
                self.constant(21, u64::from(width.bits()));
                dynasm!(self.code; .arch aarch64; b =>done; =>nonzero; rbit x21, x19; clz x21, x21);
                self.code.dynamic_label(done);
            }
            BitCountKind::ScanBackward => {
                let nonzero = self.code.new_dynamic_label();
                let done = self.code.new_dynamic_label();
                dynasm!(self.code; .arch aarch64; mov x21, xzr);
                self.zero_condition(19, true, true, nonzero);
                dynasm!(self.code; .arch aarch64; b =>done; =>nonzero);
                match width {
                    Width::Double => {
                        dynasm!(self.code; .arch aarch64; clz x16, x19; mov x17, 63)
                    }
                    _ => dynasm!(self.code; .arch aarch64; clz w16, w19; mov w17, 31),
                }
                dynasm!(self.code; .arch aarch64; sub x21, x17, x16);
                self.code.dynamic_label(done);
            }
        }
    }

    fn x64_popcount(&mut self) {
        // x19 已按宽度掩码零扩展：用 NEON CNT + ADDV 四条指令计数，不改写 x19。
        self.code.push_u32(0x9e67_0270); // fmov d16, x19
        self.code.push_u32(0x0e20_5a10); // cnt v16.8b, v16.8b
        self.code.push_u32(0x0e31_ba10); // addv b16, v16.8b
        self.code.push_u32(0x0e01_3e15); // umov w21, v16.b[0]
    }
}
