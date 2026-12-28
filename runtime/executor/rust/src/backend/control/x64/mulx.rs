//! BMI2 MULX：无标志无符号完整积与双目的提交。
use super::*;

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
        let preserve = self.preserve_deferred_layout();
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
        self.x64_commit(instruction, &[(high, 25, width), (low, 26, width)])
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
                if self.is_soft_mmu(instruction.pc) {
                    if !self.x64_guest_address(instruction, address, u16::from(width.bits() / 8))? {
                        return Ok(false);
                    }
                    self.x64_soft_mmu_load_ea(
                        instruction,
                        width,
                        24,
                        preserve,
                        Pc::Guest(instruction.pc),
                        preserve,
                    );
                } else {
                    if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
                        return Ok(false);
                    }
                    self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                    self.emit_load(width, 24, 16);
                    self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                }
            }
        }
        if width == Width::Word {
            dynasm!(self.code; .arch aarch64; mov w24, w24);
        }
        Ok(true)
    }
}
