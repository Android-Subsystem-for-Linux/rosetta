//! 普通栈操作的有效宽度独立于地址宽度和译码器的寄存器/mem_size 展示。
use super::*;

impl X64 {
    pub(super) fn stack_width(&self) -> Width {
        let prefixes = &self.instruction.prefixes;
        if prefixes.rex().is_some_and(|rex| rex.w()) || !prefixes.operand_size() {
            Width::Double
        } else {
            Width::Half
        }
    }

    pub(super) fn push(&self) -> Result<Operation, DecodeError> {
        Ok(Operation::X64Push {
            source: self.operand(0)?,
            width: self.stack_width(),
        })
    }

    pub(super) fn pop(&self) -> Result<Operation, DecodeError> {
        Ok(Operation::X64Pop {
            destination: self.operand(0)?,
            width: self.stack_width(),
        })
    }
}
