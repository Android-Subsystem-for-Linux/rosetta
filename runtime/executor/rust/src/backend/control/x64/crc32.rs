//! SSE4.2 CRC32：原生 CRC32C 指令快路径 + 无原生 CRC32 设备时的纯 Rust 冷路径回退。
use super::*;
use crate::helpers::HelperId;

impl Compiler {
    pub(in crate::backend) fn x64_crc32(
        &mut self,
        instruction: &Instruction,
        destination: Register,
        source: Operand,
        width: Width,
    ) -> Result<(), CompileError> {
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
                    self.checkpoint(Pc::Guest(instruction.pc), 0, false);
                }
                23
            }
        };
        if self.native_crc {
            let crc = self.read(Value::Register(destination), 25)?;
            match width {
                Width::Byte => dynasm!(self.code; .arch aarch64; crc32cb w23, W(crc), W(source)),
                Width::Half => dynasm!(self.code; .arch aarch64; crc32ch w23, W(crc), W(source)),
                Width::Word => dynasm!(self.code; .arch aarch64; crc32cw w23, W(crc), W(source)),
                Width::Double => dynasm!(self.code; .arch aarch64; crc32cx w23, W(crc), X(source)),
            }
        } else {
            if source != 23 {
                dynasm!(self.code; .arch aarch64; mov x23, X(source));
            }
            let crc = self.read(Value::Register(destination), 24)?;
            let bytes = u32::from(width.bits() / 8);
            dynasm!(self.code; .arch aarch64
                ; mov w24, W(crc)
                ; movk x24, bytes, LSL 32
            );
            self.emit_helper_call(HelperId::Crc32, 0);
        }
        self.write(destination, 23, Width::Double)?;
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }
}
