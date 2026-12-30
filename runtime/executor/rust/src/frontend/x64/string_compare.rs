//! SSE4.2 字符串比较的显式/隐式形式译码。
use super::*;

impl X64 {
    pub(super) fn string_compare(&self) -> Result<Operation, DecodeError> {
        let implicit = matches!(self.vector.opcode, Opcode::PCMPISTRI | Opcode::PCMPISTRM);
        let result = if matches!(self.vector.opcode, Opcode::PCMPESTRI | Opcode::PCMPISTRI) {
            StringCompareResult::Index
        } else {
            StringCompareResult::Mask
        };
        let left = self.xmm(0)?;
        let Value::Immediate(control) = self.value(self.vector_immediate()?)? else {
            return Err(self.unsupported());
        };
        // Intel SDM Vol. 2 (Type 4 例外)：PCMP{E,I}STR{I,M} 及其 VEX 形式均不要求 16 B 对齐。
        let right = if self.instruction.operand(self.vector.right).is_memory() {
            VectorSource::Memory {
                address: self.address(self.vector.right, true)?,
                aligned: false,
            }
        } else {
            VectorSource::Register(self.xmm(self.vector.right)?)
        };
        Ok(Operation::X64StringCompare {
            implicit,
            result,
            left,
            right,
            control: control as u8,
            vex: self.vector.vex,
        })
    }
}
