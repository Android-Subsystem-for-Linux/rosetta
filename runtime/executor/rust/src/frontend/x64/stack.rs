//! 普通栈操作的有效宽度独立于地址宽度和译码器的寄存器/mem_size 展示。
use super::*;

impl X64 {
    pub(super) fn stack_width(&self) -> Width {
        let prefixes = &self.instruction.prefixes;
        if self.isa == Isa::X86 {
            if prefixes.operand_size() {
                Width::Half
            } else {
                Width::Word
            }
        } else if prefixes.rex_w() || !prefixes.operand_size() {
            Width::Double
        } else {
            Width::Half
        }
    }

    pub(super) fn push(&self) -> Result<Operation, DecodeError> {
        if let Some(segment) = self.segment_operand(0) {
            return Ok(Operation::X86(X86Operation::PushSegment {
                segment,
                width: self.stack_width(),
            }));
        }
        Ok(Operation::X64Push {
            source: self.operand(0)?,
            width: self.stack_width(),
        })
    }

    pub(super) fn pop(&self) -> Result<Operation, DecodeError> {
        if let Some(segment) = self.segment_operand(0) {
            if segment == 1 {
                return Err(DecodeError::Invalid {
                    isa: self.isa,
                    pc: self.pc,
                });
            }
            return Ok(Operation::X86(X86Operation::PopSegment {
                segment,
                width: self.stack_width(),
            }));
        }
        Ok(Operation::X64Pop {
            destination: self.operand(0)?,
            width: self.stack_width(),
        })
    }
}
