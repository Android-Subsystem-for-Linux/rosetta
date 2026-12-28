//! SSE4.2 CRC32 的同多项式原生 CRC 发射。
use super::*;

impl Compiler {
    pub(in crate::backend) fn x64_crc32(
        &mut self,
        instruction: &Instruction,
        destination: Register,
        source: Operand,
        width: Width,
    ) -> Result<(), CompileError> {
        if !self.native_crc {
            return Err(CompileError::Unsupported("x64 CRC32 requires native CRC32"));
        }
        let source = match source {
            Operand::Value(value) => self.read(value, 23)?,
            Operand::Memory(address) => {
                let bytes = width.bits() / 8;
                if self.is_soft_mmu(instruction.pc) {
                    if !self.x64_guest_address(instruction, address, u16::from(bytes))? {
                        return Ok(());
                    }
                    self.x64_soft_mmu_load_ea(
                        instruction,
                        width,
                        23,
                        0,
                        Pc::Guest(instruction.pc),
                        0,
                    );
                } else {
                    if !self.x64_memory_address(instruction, address, bytes)? {
                        return Ok(());
                    }
                    self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                    self.emit_load(width, 23, 16);
                }
                23
            }
        };
        let crc = self.read(Value::Register(destination), 25)?;
        match width {
            Width::Byte => dynasm!(self.code; .arch aarch64; crc32cb w23, W(crc), W(source)),
            Width::Half => dynasm!(self.code; .arch aarch64; crc32ch w23, W(crc), W(source)),
            Width::Word => dynasm!(self.code; .arch aarch64; crc32cw w23, W(crc), W(source)),
            Width::Double => dynasm!(self.code; .arch aarch64; crc32cx w23, W(crc), X(source)),
        }
        self.write(destination, 23, Width::Double)?;
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }
}
