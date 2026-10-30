//! SSE4.2 CRC32 的同多项式原生 CRC 发射。
#![expect(
    clippy::useless_conversion,
    reason = "dynasm 动态寄存器包装展开为宏所需的同类型 Into，不能用普通 Rust 语法替代"
)]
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
                if !self.x64_memory_address(instruction, address, bytes)? {
                    return Ok(());
                }
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                match width {
                    Width::Byte => dynasm!(self.code; .arch aarch64; ldrb w23, [x16]),
                    Width::Half => dynasm!(self.code; .arch aarch64; ldrh w23, [x16]),
                    Width::Word => dynasm!(self.code; .arch aarch64; ldr w23, [x16]),
                    Width::Double => dynasm!(self.code; .arch aarch64; ldr x23, [x16]),
                }
                self.x64_read_barrier();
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
