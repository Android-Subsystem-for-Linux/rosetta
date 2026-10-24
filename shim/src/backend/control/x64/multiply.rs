//! x64 整数乘法：完整高低积、单/双目的提交与按需 CF/OF。
use super::*;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
#[expect(
    clippy::identity_op,
    reason = "dynasm immediate operands generate constant arithmetic"
)]
impl Compiler {
    pub(in crate::backend) fn x64_multiply(
        &mut self,
        instruction: &Instruction,
        kind: MultiplyKind,
        destination: Option<Register>,
        left: Operand,
        right: Operand,
        width: Width,
    ) -> Result<(), CompileError> {
        if destination.is_some() && width == Width::Byte
            || matches!(left, Operand::Memory(_)) && matches!(right, Operand::Memory(_))
        {
            return Err(CompileError::Unsupported("x64 multiply operands"));
        }
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        if !self.x64_multiply_operand(instruction, left, 23, width, preserve)?
            || !self.x64_multiply_operand(instruction, right, 24, width, preserve)?
        {
            return Ok(());
        }
        self.x64_multiply_value(kind, width);
        dynasm!(self.code; .arch aarch64; mov x20, xzr);
        self.constant(22, kind.flag_tag(width));
        self.known_flags = None;

        let writes = match (destination, width) {
            (Some(destination), _) => vec![(destination, 21, width)],
            (None, Width::Byte) => vec![(Register::Gpr(0), 17, Width::Half)],
            (None, _) => vec![(Register::Gpr(0), 21, width), (Register::Gpr(2), 19, width)],
        };
        let layout = self.layout(Layout {
            bindings: writes
                .iter()
                .map(|&(register, _, _)| Binding {
                    register,
                    location: Location::Frame(register),
                })
                .collect(),
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), layout, false);
        for (destination, source, width) in writes {
            self.write(destination, source, width)?;
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    fn x64_multiply_operand(
        &mut self,
        instruction: &Instruction,
        operand: Operand,
        scratch: u8,
        width: Width,
        preserve: u32,
    ) -> Result<bool, CompileError> {
        match operand {
            Operand::Value(value) => {
                let source = self.read(value, scratch)?;
                if source != scratch {
                    dynasm!(self.code; .arch aarch64; mov X(scratch), X(source));
                }
            }
            Operand::Memory(address) => {
                if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
                    return Ok(false);
                }
                dynasm!(self.code; .arch aarch64; dmb ish);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                match width {
                    Width::Byte => dynasm!(self.code; .arch aarch64; ldrb W(scratch), [x16]),
                    Width::Half => dynasm!(self.code; .arch aarch64; ldrh W(scratch), [x16]),
                    Width::Word => dynasm!(self.code; .arch aarch64; ldr W(scratch), [x16]),
                    Width::Double => dynasm!(self.code; .arch aarch64; ldr X(scratch), [x16]),
                }
                self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                dynasm!(self.code; .arch aarch64; dmb ish);
            }
        }
        Ok(true)
    }

    fn x64_multiply_value(&mut self, kind: MultiplyKind, width: Width) {
        if width == Width::Double {
            dynasm!(self.code; .arch aarch64; mul x21, x23, x24);
            match kind {
                MultiplyKind::Unsigned => {
                    dynasm!(self.code; .arch aarch64; umulh x19, x23, x24)
                }
                MultiplyKind::Signed => {
                    dynasm!(self.code; .arch aarch64; smulh x19, x23, x24)
                }
            }
            return;
        }
        if matches!(width, Width::Byte | Width::Half) {
            let bits = width.bits();
            match kind {
                MultiplyKind::Unsigned => {
                    let mask = width.mask();
                    dynasm!(self.code; .arch aarch64; and x23, x23, mask; and x24, x24, mask);
                }
                MultiplyKind::Signed => {
                    dynasm!(self.code; .arch aarch64;
                        sbfx x23, x23, 0, u32::from(bits);
                        sbfx x24, x24, 0, u32::from(bits)
                    );
                }
            }
            dynasm!(self.code; .arch aarch64; mul x17, x23, x24);
        } else {
            match kind {
                MultiplyKind::Unsigned => {
                    dynasm!(self.code; .arch aarch64; umull x17, w23, w24)
                }
                MultiplyKind::Signed => {
                    dynasm!(self.code; .arch aarch64; smull x17, w23, w24)
                }
            }
        }
        let bits = width.bits();
        match kind {
            MultiplyKind::Unsigned => {
                dynasm!(self.code; .arch aarch64; lsr x19, x17, u32::from(bits))
            }
            MultiplyKind::Signed => {
                dynasm!(self.code; .arch aarch64; asr x19, x17, u32::from(bits))
            }
        }
        let mask = width.mask();
        dynasm!(self.code; .arch aarch64; and x21, x17, mask);
    }
}
