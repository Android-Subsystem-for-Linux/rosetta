//! SSSE3 的水平、符号、乘加和 abs 指令；使用通用 A64 lane 序列。
use super::*;

impl Compiler {
    pub(super) fn vector_horizontal(
        &mut self,
        destination: u8,
        left: u8,
        right: u8,
        width: Width,
        subtract: bool,
        saturating: bool,
    ) -> Result<(), CompileError> {
        let size = match width {
            Width::Half => 1,
            Width::Word => 2,
            _ => return Err(CompileError::Unsupported("SSSE3 horizontal width")),
        };
        if !subtract && !saturating {
            self.vector_three_registers(0x4e20_bc00 | (size << 22), destination, left, right);
            return Ok(());
        }
        let (first, opcode) = if subtract {
            (
                0x4e00_5800,
                if saturating { 0x4e20_2c00 } else { 0x6e20_8400 },
            )
        } else {
            (0x4e00_1800, 0x4e20_0c00)
        };
        self.vector_three_registers(first | (size << 22), 17, left, right);
        let second = if first == 0x4e00_5800 {
            0x4e00_1800
        } else {
            0x4e00_5800
        };
        self.vector_three_registers(second | (size << 22), 18, left, right);
        self.vector_three_registers(opcode | (size << 22), 18, 18, 17);
        self.vector_move(destination, 18, SimdWidth::Quad)
    }

    pub(super) fn vector_sign(
        &mut self,
        destination: u8,
        left: u8,
        right: u8,
        width: Width,
    ) -> Result<(), CompileError> {
        let size = Self::ssse3_size(width)?;
        self.vector_two_registers(0x6e20_b800 | (size << 22), 17, left);
        self.vector_two_registers(0x4e20_a800 | (size << 22), 18, right);
        self.vector_three_registers(0x6ee0_1c00, 17, left, 18);
        self.vector_two_registers(0x4e20_9800 | (size << 22), 18, right);
        self.vector_three_registers(0x4e60_1c00, 19, 17, 18);
        self.vector_move(destination, 19, SimdWidth::Quad)
    }

    pub(super) fn vector_mulhrsw(
        &mut self,
        destination: u8,
        left: u8,
        right: u8,
    ) -> Result<(), CompileError> {
        self.vector_three_registers(0x0e60_c000, 17, left, right);
        self.vector_three_registers(0x4e60_c000, 18, left, right);
        self.vector_two_registers(0x4f31_2400, 17, 17);
        self.vector_two_registers(0x4f31_2400, 18, 18);
        self.vector_two_registers(0x0e61_2800, 19, 17);
        self.vector_two_registers(0x4e61_2800, 19, 18);
        self.vector_move(destination, 19, SimdWidth::Quad)
    }

    pub(super) fn vector_maddubsw(
        &mut self,
        destination: u8,
        left: u8,
        right: u8,
    ) -> Result<(), CompileError> {
        self.vector_two_registers(0x2f08_a400, 17, left);
        self.vector_two_registers(0x0f08_a400, 18, right);
        self.vector_three_registers(0x4e60_9c00, 17, 17, 18);
        self.vector_two_registers(0x4e60_2800, 17, 17);
        self.vector_two_registers(0x6f08_a400, 19, left);
        self.vector_two_registers(0x4f08_a400, 20, right);
        self.vector_two_registers(0x0e61_4800, 17, 17);
        self.vector_three_registers(0x4e60_9c00, 19, 19, 20);
        self.vector_two_registers(0x4e60_2800, 19, 19);
        self.vector_two_registers(0x4e61_4800, 17, 19);
        self.vector_move(destination, 17, SimdWidth::Quad)
    }

    pub(super) fn vector_unary(
        &mut self,
        instruction: &Instruction,
        kind: VectorUnary,
        destination: u8,
        source: VectorSource,
    ) -> Result<(), CompileError> {
        self.vector_index(destination)?;
        let source = match source {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                register
            }
            VectorSource::Memory { address, aligned } => {
                let Some(access) = self.vector_access(instruction, address, 16, aligned)? else {
                    return Ok(());
                };
                self.vector_load(instruction, SimdWidth::Quad, access);
                self.vector_capture(
                    instruction,
                    VectorCompletion::Unary {
                        kind,
                        destination,
                        source: 16,
                    },
                );
                16
            }
        };
        match kind {
            VectorUnary::Abs(width) => {
                let size = Self::ssse3_size(width)?;
                self.vector_two_registers(0x4e20_b800 | (size << 22), destination, source);
            }
        }
        Ok(())
    }

    fn ssse3_size(width: Width) -> Result<u32, CompileError> {
        match width {
            Width::Byte => Ok(0),
            Width::Half => Ok(1),
            Width::Word => Ok(2),
            _ => Err(CompileError::Unsupported("SSSE3 lane width")),
        }
    }

    pub(super) fn vector_two_registers(&mut self, word: u32, destination: u8, source: u8) {
        self.code
            .push_u32(word | (u32::from(source) << 5) | u32::from(destination));
    }
}
