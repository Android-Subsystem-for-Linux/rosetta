//! x86 传统与 32 位指令（LOOP、PUSHAD/POPAD、ENTER、XLAT、BCD、ARPL、段寄存器、标志位）译码。
use super::*;

impl X64 {
    pub(super) fn x86_loop(&self, condition: Option<bool>) -> Result<Operation, DecodeError> {
        let Value::Immediate(offset) = self.value(0)? else {
            return Err(self.unsupported());
        };
        let count_width = match self.address_width() {
            AddressWidth::Bits64 => Width::Double,
            AddressWidth::Bits32 => Width::Word,
            AddressWidth::Bits16 => Width::Half,
        };
        Ok(Operation::X86(X86Operation::Loop {
            count_width,
            condition,
            target: self.target_pc(offset),
        }))
    }

    pub(super) fn x86_enter(&self) -> Result<Operation, DecodeError> {
        let Value::Immediate(frame_size) = self.value(0)? else {
            return Err(self.unsupported());
        };
        let Value::Immediate(nesting) = self.value(1)? else {
            return Err(self.unsupported());
        };
        Ok(Operation::X86(X86Operation::Enter {
            frame_size: frame_size as u16,
            nesting: (nesting as u8) & 31,
            width: self.stack_width(),
        }))
    }

    pub(super) fn x86_xlat(&self) -> Result<Operation, DecodeError> {
        Ok(Operation::X86(X86Operation::Xlat {
            address_width: self.address_width(),
            segment: self.segment(),
        }))
    }

    pub(super) fn x86_bcd(&self, op: X86BcdOp) -> Result<Operation, DecodeError> {
        if self.isa != Isa::X86 {
            return Err(self.unsupported());
        }
        Ok(Operation::X86(X86Operation::Bcd(op)))
    }

    pub(super) fn x86_bcd_imm(&self, is_aam: bool) -> Result<Operation, DecodeError> {
        if self.isa != Isa::X86 {
            return Err(self.unsupported());
        }
        let Value::Immediate(base) = self.value(0)? else {
            return Err(self.unsupported());
        };
        let op = if is_aam {
            X86BcdOp::Aam(base as u8)
        } else {
            X86BcdOp::Aad(base as u8)
        };
        Ok(Operation::X86(X86Operation::Bcd(op)))
    }

    pub(super) fn x86_arpl(&self) -> Result<Operation, DecodeError> {
        if self.isa != Isa::X86 {
            return Err(self.unsupported());
        }
        let Value::Register(source) = self.value(1)? else {
            return Err(self.unsupported());
        };
        Ok(Operation::X86(X86Operation::Arpl {
            destination: self.operand(0)?,
            source,
        }))
    }

    pub(super) fn segment_operand(&self, index: u8) -> Option<u8> {
        match self.instruction.operand(index) {
            DecodedOperand::Register { reg } if reg.class() == RegClass::S && reg.num() < 6 => {
                Some(reg.num())
            }
            _ => None,
        }
    }

    pub(super) fn mov_segment(&self) -> Result<Option<Operation>, DecodeError> {
        if let Some(segment) = self.segment_operand(0) {
            if segment == 1 {
                return Err(DecodeError::Invalid {
                    isa: self.isa,
                    pc: self.pc,
                });
            }
            return Ok(Some(Operation::X86(X86Operation::WriteSegment {
                segment,
                source: self.operand(1)?,
            })));
        }
        if let Some(segment) = self.segment_operand(1) {
            let destination = self.operand(0)?;
            let width = if self.instruction.operand(0).is_memory() {
                Width::Half
            } else {
                self.width(0)?
            };
            return Ok(Some(Operation::X86(X86Operation::ReadSegment {
                segment,
                destination,
                width,
            })));
        }
        Ok(None)
    }
}
