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
                self.x64_commit(instruction, &[(register, 21, width)])?;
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
        self.deferred_tag(kind.flag_tag(width));
        dynasm!(self.code; .arch aarch64; lsl x26, x26, 6; orr x22, x22, x26);
        self.known_flags = None;
    }
}
