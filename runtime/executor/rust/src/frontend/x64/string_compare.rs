//! SSE4.2 字符串比较的显式/隐式形式译码。
use super::*;

impl X64 {
    pub(super) fn string_compare(&self) -> Result<Operation, DecodeError> {
        let implicit = matches!(
            self.instruction.opcode(),
            Opcode::PCMPISTRI | Opcode::PCMPISTRM
        );
        let result = if matches!(
            self.instruction.opcode(),
            Opcode::PCMPESTRI | Opcode::PCMPISTRI
        ) {
            StringCompareResult::Index
        } else {
            StringCompareResult::Mask
        };
        let left = self.xmm(0)?;
        let Value::Immediate(control) = self.value(2)? else {
            return Err(self.unsupported());
        };
        Ok(Operation::X64StringCompare {
            implicit,
            result,
            left,
            right: self.vector_source(1)?,
            control: control as u8,
        })
    }
}
