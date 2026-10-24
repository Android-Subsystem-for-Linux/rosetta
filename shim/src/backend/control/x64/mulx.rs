//! BMI2 MULX：无标志无符号完整积与双目的提交。
use super::*;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub(in crate::backend) fn x64_mulx(
        &mut self,
        instruction: &Instruction,
        high: Register,
        low: Register,
        source: Operand,
        width: Width,
    ) -> Result<(), CompileError> {
        if !matches!(width, Width::Word | Width::Double) {
            return Err(CompileError::Unsupported("x64 MULX width"));
        }
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        let multiplicand = self.read(Value::Register(Register::Gpr(2)), 23)?;
        if multiplicand != 23 {
            dynasm!(self.code; .arch aarch64; mov x23, X(multiplicand));
        }
        if !self.x64_mulx_source(instruction, source, width, preserve)? {
            return Ok(());
        }
        match width {
            Width::Word => {
                dynasm!(self.code; .arch aarch64; umull x26, w23, w24; lsr x25, x26, 32; mov w26, w26)
            }
            Width::Double => {
                dynasm!(self.code; .arch aarch64; mul x26, x23, x24; umulh x25, x23, x24)
            }
            _ => unreachable!(),
        }
        self.known_flags = None;
        let layout = self.layout(Layout {
            bindings: [high, low]
                .into_iter()
                .map(|register| Binding {
                    register,
                    location: Location::Frame(register),
                })
                .collect(),
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), layout, false);
        self.write(high, 25, width)?;
        self.write(low, 26, width)?;
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    fn x64_mulx_source(
        &mut self,
        instruction: &Instruction,
        source: Operand,
        width: Width,
        preserve: u32,
    ) -> Result<bool, CompileError> {
        match source {
            Operand::Value(value) => {
                let source = self.read(value, 24)?;
                if source != 24 {
                    dynasm!(self.code; .arch aarch64; mov x24, X(source));
                }
            }
            Operand::Memory(address) => {
                if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
                    return Ok(false);
                }
                dynasm!(self.code; .arch aarch64; dmb ish);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                match width {
                    Width::Word => dynasm!(self.code; .arch aarch64; ldr w24, [x16]),
                    Width::Double => dynasm!(self.code; .arch aarch64; ldr x24, [x16]),
                    _ => unreachable!("validated MULX width"),
                }
                self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                dynasm!(self.code; .arch aarch64; dmb ish);
            }
        }
        if width == Width::Word {
            dynasm!(self.code; .arch aarch64; mov w24, w24);
        }
        Ok(true)
    }
}
