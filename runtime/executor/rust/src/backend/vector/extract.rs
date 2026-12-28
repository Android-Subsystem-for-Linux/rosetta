//! PEXTR 的 lane 提取、零扩展与窄内存提交。
use super::*;

impl Compiler {
    pub(super) fn vector_extract_general(
        &mut self,
        instruction: &Instruction,
        destination: Operand,
        source: u8,
        width: Width,
        lane: u8,
    ) -> Result<(), CompileError> {
        let (base, shift) = match width {
            Width::Byte => (0x4e01_0400, 17),
            Width::Half => (0x4e02_0400, 18),
            Width::Word => (0x4e04_0400, 19),
            Width::Double => (0x4e08_0400, 20),
        };
        if lane >= 16 / (width.bits() / 8) {
            return Err(CompileError::Unsupported("vector extract lane"));
        }
        self.code
            .push_u32(base | (u32::from(lane) << shift) | (u32::from(source) << 5) | 16);
        if width == Width::Double {
            self.code.push_u32(0x9e66_0000 | (16 << 5) | 23);
        } else {
            self.code.push_u32(0x1e26_0000 | (16 << 5) | 23);
        }
        match width {
            Width::Byte => dynasm!(self.code; .arch aarch64; and w23, w23, 0xff),
            Width::Half => dynasm!(self.code; .arch aarch64; and w23, w23, 0xffff),
            _ => {}
        }
        match destination {
            Operand::Value(Value::Register(register)) => self.write(
                register,
                23,
                if width == Width::Double {
                    Width::Double
                } else {
                    Width::Word
                },
            )?,
            Operand::Memory(address) => self.vector_extract_memory(instruction, address, width)?,
            Operand::Value(Value::Immediate(_) | Value::GuestPc(_)) => {
                return Err(CompileError::Unsupported(
                    "vector extract immediate destination",
                ));
            }
        }
        Ok(())
    }

    fn vector_extract_memory(
        &mut self,
        instruction: &Instruction,
        address: Address,
        width: Width,
    ) -> Result<(), CompileError> {
        let bytes = width.bits() / 8;
        if self.is_soft_mmu(instruction.pc) {
            if !self.x64_guest_address(instruction, address, u16::from(bytes))? {
                return Ok(());
            }
            self.x64_soft_mmu_store_ea(
                instruction,
                width,
                23,
                0,
                Pc::Guest(instruction.next_pc()),
                0,
            );
            return Ok(());
        }
        if !self.x64_memory_address(instruction, address, bytes)? {
            return Ok(());
        }
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        match width {
            Width::Byte => dynasm!(self.code; .arch aarch64; strb w23, [x16]),
            Width::Half => dynasm!(self.code; .arch aarch64; strh w23, [x16]),
            Width::Word => dynasm!(self.code; .arch aarch64; str w23, [x16]),
            Width::Double => dynasm!(self.code; .arch aarch64; str x23, [x16]),
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }
}
