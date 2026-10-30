//! 打包、饱和整数、平均、绝对差求和与 64 位 lane 替换。
use super::*;

impl Compiler {
    pub(super) fn vector_packed(
        &mut self,
        kind: VectorBinary,
        destination: u8,
        left: u8,
        right: u8,
    ) -> Result<(), CompileError> {
        match kind {
            VectorBinary::Pack { to, unsigned } => {
                let (low, high) = match (to, unsigned) {
                    (Width::Byte, false) => (0x0e21_4800, 0x4e21_4800),
                    (Width::Byte, true) => (0x2e21_2800, 0x6e21_2800),
                    (Width::Half, false) => (0x0e61_4800, 0x4e61_4800),
                    (Width::Half, true) => (0x2e61_2800, 0x6e61_2800),
                    _ => return Err(CompileError::Unsupported("packed narrowing width")),
                };
                self.vector_two_registers(low, 17, left);
                self.vector_two_registers(high, 17, right);
                self.vector_move(destination, 17, SimdWidth::Quad)
            }
            VectorBinary::Saturating {
                width,
                signed,
                subtract,
            } => {
                let size = match width {
                    Width::Byte => 0,
                    Width::Half => 1,
                    Width::Word => 2,
                    _ => return Err(CompileError::Unsupported("packed saturation width")),
                };
                let word = match (signed, subtract) {
                    (true, false) => 0x4e20_0c00,
                    (true, true) => 0x4e20_2c00,
                    (false, false) => 0x6e20_0c00,
                    (false, true) => 0x6e20_2c00,
                };
                self.vector_three_registers(word | (size << 22), destination, left, right);
                Ok(())
            }
            VectorBinary::RoundedAverage(width) => {
                let size = match width {
                    Width::Byte => 0,
                    Width::Half => 1,
                    _ => return Err(CompileError::Unsupported("packed average width")),
                };
                self.vector_three_registers(0x6e20_1400 | (size << 22), destination, left, right);
                Ok(())
            }
            VectorBinary::SumAbsoluteDifference => {
                self.vector_three_registers(0x6e20_7400, 17, left, right);
                self.vector_two_registers(0x6e20_2800, 17, 17);
                self.vector_two_registers(0x6e60_2800, 17, 17);
                self.vector_two_registers(0x6ea0_2800, 17, 17);
                self.vector_move(destination, 17, SimdWidth::Quad)
            }
            _ => Err(CompileError::Unsupported("packed integer operation")),
        }
    }

    pub(super) fn vector_insert_lane(
        &mut self,
        destination: u8,
        source: u8,
        destination_high: bool,
        source_high: bool,
    ) {
        self.vector_insert(
            destination,
            u8::from(destination_high),
            source,
            u8::from(source_high),
            3,
        );
    }
}
