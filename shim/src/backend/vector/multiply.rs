//! 向量乘积先在临时向量中扩宽、选位，最后一条指令提交guest目的。
use super::*;

impl Compiler {
    pub(super) fn vector_multiply(
        &mut self,
        kind: VectorMultiply,
        destination: u8,
        left: u8,
        right: u8,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::X64 {
            return Err(CompileError::Unsupported(
                "vector multiply requires x64 scratch bank",
            ));
        }
        match kind {
            VectorMultiply::Low16 => {
                self.vector_three_registers(0x4e60_9c00, destination, left, right)
            }
            VectorMultiply::Low32 => {
                self.vector_three_registers(0x4ea0_9c00, destination, left, right)
            }
            VectorMultiply::EvenSigned32 | VectorMultiply::EvenUnsigned32 => {
                self.vector_three_registers(0x4e80_1800, 17, left, left);
                let other = if left == right {
                    17
                } else {
                    self.vector_three_registers(0x4e80_1800, 18, right, right);
                    18
                };
                let word = if kind == VectorMultiply::EvenSigned32 {
                    0x0ea0_c000
                } else {
                    0x2ea0_c000
                };
                self.vector_three_registers(word, destination, 17, other);
            }
            VectorMultiply::RoundedHighSigned16 => self.vector_mulhrsw(destination, left, right)?,
            VectorMultiply::PairAddUnsignedSigned8Saturating => {
                self.vector_maddubsw(destination, left, right)?
            }
            VectorMultiply::HighSigned16
            | VectorMultiply::HighUnsigned16
            | VectorMultiply::PairAddSigned16 => {
                let word = if kind == VectorMultiply::HighUnsigned16 {
                    0x2e60_c000
                } else {
                    0x0e60_c000
                };
                self.vector_three_registers(word, 17, left, right);
                self.vector_three_registers(word | (1 << 30), 18, left, right);
                let combine = if kind == VectorMultiply::PairAddSigned16 {
                    0x4ea0_bc00
                } else {
                    0x4e40_5800
                };
                self.vector_three_registers(combine, destination, 17, 18);
            }
        }
        Ok(())
    }
}
