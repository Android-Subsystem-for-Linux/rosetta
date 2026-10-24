//! POPCNT/LZCNT/TZCNT/BSF/BSR：独立零输入语义与按需标志。
use super::*;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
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
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        if !self.x64_bit_count_source(instruction, source, width, preserve)? {
            return Ok(());
        }
        self.x64_bit_count_value(kind, width);
        dynasm!(self.code; .arch aarch64; mov x20, xzr);
        self.constant(22, kind.flag_tag(width));
        self.known_flags = None;
        let layout = self.layout(Layout {
            bindings: vec![Binding {
                register: destination,
                location: Location::Frame(destination),
            }],
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), layout, false);
        let done = self.code.new_dynamic_label();
        if matches!(kind, BitCountKind::ScanForward | BitCountKind::ScanBackward) {
            self.zero_condition(19, true, false, done);
        }
        self.write(destination, 21, width)?;
        self.code.dynamic_label(done);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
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
                if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
                    return Ok(false);
                }
                dynasm!(self.code; .arch aarch64; dmb ish);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                match width {
                    Width::Half => dynasm!(self.code; .arch aarch64; ldrh w19, [x16]),
                    Width::Word => dynasm!(self.code; .arch aarch64; ldr w19, [x16]),
                    Width::Double => dynasm!(self.code; .arch aarch64; ldr x19, [x16]),
                    Width::Byte => unreachable!("validated bit count width"),
                }
                self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                dynasm!(self.code; .arch aarch64; dmb ish);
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
        dynasm!(self.code; .arch aarch64;
            mov x21, x19;
            lsr x23, x21, 1;
            and x23, x23, 0x5555_5555_5555_5555;
            sub x21, x21, x23;
            lsr x23, x21, 2;
            and x21, x21, 0x3333_3333_3333_3333;
            and x23, x23, 0x3333_3333_3333_3333;
            add x21, x21, x23;
            lsr x23, x21, 4;
            add x21, x21, x23;
            and x21, x21, 0x0f0f_0f0f_0f0f_0f0f;
            lsl x23, x21, 8;
            add x21, x21, x23;
            lsl x23, x21, 16;
            add x21, x21, x23;
            lsl x23, x21, 32;
            add x21, x21, x23;
            lsr x21, x21, 56
        );
    }
}
