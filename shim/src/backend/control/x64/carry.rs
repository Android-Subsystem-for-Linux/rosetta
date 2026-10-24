//! x64 ADC/SBB：旧 CF 参与结果，独立记录保证后续条件与冷边界一致。
use super::*;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub(in crate::backend) fn x64_carry_binary(
        &mut self,
        instruction: &Instruction,
        kind: CarryBinaryKind,
        destination: Operand,
        left: Operand,
        right: Operand,
        width: Width,
    ) -> Result<(), CompileError> {
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        match destination {
            Operand::Value(Value::Register(register)) => {
                if left != Operand::Value(Value::Register(register)) {
                    return Err(CompileError::Register);
                }
                self.x64_capture_carry()?;
                let source = self.read(Value::Register(register), 19)?;
                if source != 19 {
                    dynasm!(self.code; .arch aarch64; mov x19, X(source));
                }
                match right {
                    Operand::Value(value) => {
                        let source = self.read(value, 20)?;
                        if source != 20 {
                            dynasm!(self.code; .arch aarch64; mov x20, X(source));
                        }
                    }
                    Operand::Memory(address) => {
                        if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
                            return Ok(());
                        }
                        dynasm!(self.code; .arch aarch64; mov x23, x16; dmb ish);
                        self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                        self.x64_carry_load(width, 20);
                        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                        dynasm!(self.code; .arch aarch64; dmb ish);
                    }
                }
                self.x64_carry_value(kind, width);
                let layout = self.layout(Layout {
                    bindings: vec![Binding {
                        register,
                        location: Location::Frame(register),
                    }],
                    preserve_deferred: true,
                    ..Layout::default()
                });
                self.checkpoint(Pc::Guest(instruction.pc), layout, false);
                self.write(register, 21, width)?;
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            }
            Operand::Memory(address) => {
                if left != Operand::Memory(address) {
                    return Err(CompileError::Register);
                }
                let Operand::Value(value) = right else {
                    return Err(CompileError::Unsupported("x64 ADC/SBB two memory operands"));
                };
                self.x64_capture_carry()?;
                let source = self.read(value, 20)?;
                if source != 20 {
                    dynasm!(self.code; .arch aarch64; mov x20, X(source));
                }
                if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
                    return Ok(());
                }
                dynasm!(self.code; .arch aarch64; mov x23, x16; dmb ish);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                self.x64_carry_load(width, 19);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                dynasm!(self.code; .arch aarch64; dmb ish);
                self.x64_carry_value(kind, width);
                dynasm!(self.code; .arch aarch64; mov x16, x23);
                self.x64_write_probe(instruction, width.bits() / 8, true);
                dynasm!(self.code; .arch aarch64; dmb ish);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                match width {
                    Width::Byte => dynasm!(self.code; .arch aarch64; strb w21, [x23]),
                    Width::Half => dynasm!(self.code; .arch aarch64; strh w21, [x23]),
                    Width::Word => dynasm!(self.code; .arch aarch64; str w21, [x23]),
                    Width::Double => dynasm!(self.code; .arch aarch64; str x21, [x23]),
                }
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                dynasm!(self.code; .arch aarch64; dmb ish);
            }
            _ => return Err(CompileError::Register),
        }
        Ok(())
    }

    fn x64_carry_load(&mut self, width: Width, destination: u8) {
        match width {
            Width::Byte => dynasm!(self.code; .arch aarch64; ldrb W(destination), [x23]),
            Width::Half => dynasm!(self.code; .arch aarch64; ldrh W(destination), [x23]),
            Width::Word => dynasm!(self.code; .arch aarch64; ldr W(destination), [x23]),
            Width::Double => dynasm!(self.code; .arch aarch64; ldr X(destination), [x23]),
        }
    }

    fn x64_carry_value(&mut self, kind: CarryBinaryKind, width: Width) {
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x19, x19, mask; and x20, x20, mask);
        }
        match kind {
            CarryBinaryKind::Add => {
                dynasm!(self.code; .arch aarch64; add x21, x19, x20; add x21, x21, x26)
            }
            CarryBinaryKind::Subtract => {
                dynasm!(self.code; .arch aarch64; sub x21, x19, x20; sub x21, x21, x26)
            }
        }
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x21, x21, mask);
        }
        self.constant(22, kind.flag_tag(width));
        dynasm!(self.code; .arch aarch64; lsl x26, x26, 6; orr x22, x22, x26);
        self.known_flags = None;
    }

    /// 给条件分派构造 ADC/SBB 的完整 RFLAGS，只使用 x16/x17。
    pub(in crate::backend) fn x64_carry_deferred_flags(&mut self) {
        let narrow = self.code.new_dynamic_label();
        let word = self.code.new_dynamic_label();
        let byte = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.x64_bit_condition(22, 4, false, narrow);
        self.x64_bit_condition(22, 3, false, word);
        self.x64_carry_flags_width(Width::Double);
        dynasm!(self.code; .arch aarch64; b =>done; =>word);
        self.x64_carry_flags_width(Width::Word);
        dynasm!(self.code; .arch aarch64; b =>done; =>narrow);
        self.x64_bit_condition(22, 3, false, byte);
        self.x64_carry_flags_width(Width::Half);
        dynasm!(self.code; .arch aarch64; b =>done; =>byte);
        self.x64_carry_flags_width(Width::Byte);
        self.code.dynamic_label(done);
    }

    fn x64_carry_flags_width(&mut self, width: Width) {
        let subtract = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.x64_bit_condition(22, 5, true, subtract);
        self.x64_carry_flags_kind(width, false);
        dynasm!(self.code; .arch aarch64; b =>done; =>subtract);
        self.x64_carry_flags_kind(width, true);
        self.code.dynamic_label(done);
    }

    fn x64_carry_flags_kind(&mut self, width: Width, subtract: bool) {
        let old_carry = self.code.new_dynamic_label();
        let carry_done = self.code.new_dynamic_label();
        let bits = u32::from(width.bits());
        let mask = width.mask();
        // CMP 的 NZCV 在后续无 S 的 OF 计算中保持有效，最后再取回 CF。
        self.x64_carry_compare(width, mask, subtract);
        if subtract {
            dynasm!(self.code; .arch aarch64; eor x17, x19, x20; eor x16, x19, x21; and x17, x17, x16);
        } else {
            dynasm!(self.code; .arch aarch64; eor x17, x19, x20; mvn x17, x17; eor x16, x19, x21; and x17, x17, x16);
        }
        self.constant(16, 1u64 << (bits - 1));
        dynasm!(self.code; .arch aarch64; and x17, x17, x16; lsr x17, x17, bits - 1; lsl x17, x17, 11; mov x16, x17);
        self.x64_bit_condition(22, 6, true, old_carry);
        dynasm!(self.code; .arch aarch64; cset x17, cc; b =>carry_done; =>old_carry; cset x17, ls);
        self.code.dynamic_label(carry_done);
        dynasm!(self.code; .arch aarch64; orr x16, x16, x17);
        dynasm!(self.code; .arch aarch64;
            eor x17, x19, x20;
            eor x17, x17, x21;
            and x17, x17, 0x10;
            orr x16, x16, x17;
            eor x17, x21, x21, LSR 4;
            eor x17, x17, x17, LSR 2;
            eor x17, x17, x17, LSR 1;
            and x17, x17, 1;
            eor x17, x17, 1;
            lsl x17, x17, 2;
            orr x16, x16, x17
        );
        if width == Width::Double {
            dynasm!(self.code; .arch aarch64; cmp x21, 0; cset x17, eq);
        } else {
            dynasm!(self.code; .arch aarch64; and x17, x21, mask; cmp x17, 0; cset x17, eq);
        }
        dynasm!(self.code; .arch aarch64; lsl x17, x17, 6; orr x16, x16, x17; lsr x17, x21, bits - 1; and x17, x17, 1; lsl x17, x17, 7; orr x16, x16, x17);
    }

    fn x64_carry_compare(&mut self, width: Width, mask: u64, subtract: bool) {
        if width == Width::Double {
            if subtract {
                dynasm!(self.code; .arch aarch64; cmp x19, x20);
            } else {
                dynasm!(self.code; .arch aarch64; cmp x21, x19);
            }
        } else if subtract {
            dynasm!(self.code; .arch aarch64; and x16, x19, mask; and x17, x20, mask; cmp x16, x17);
        } else {
            dynasm!(self.code; .arch aarch64; and x16, x21, mask; and x17, x19, mask; cmp x16, x17);
        }
    }
}
