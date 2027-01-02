//! MMX 寄存器银行识别与既有 SIMD 操作描述的复用。
use super::*;

impl X64 {
    pub(super) fn mmx_present(&self) -> bool {
        if self.instruction.opcode() == Opcode::EMMS {
            return true;
        }
        (0..self.instruction.operand_count()).any(|index| {
            matches!(
                self.instruction.operand(index),
                DecodedOperand::Register { reg } if reg.class() == RegClass::Mm
            )
        })
    }

    pub(super) fn mmx_operation(&self) -> Result<Operation, DecodeError> {
        match self.instruction.opcode() {
            Opcode::MOVD | Opcode::MOVQ => return self.mmx_move(),
            Opcode::MOVNTQ => return self.mmx_movntq(),
            Opcode::MASKMOVQ => return self.mmx_maskmovq(),
            Opcode::EMMS => return Ok(Operation::Mmx(MmxOperation::Empty)),
            Opcode::PSHUFW => {
                let Value::Immediate(control) = self.value(2)? else {
                    return Err(self.unsupported());
                };
                return Ok(Operation::Mmx(MmxOperation::Vector(VectorOp::Shuffle {
                    kind: VectorShuffle::LowWords,
                    destination: self.mm(0)?,
                    left: self.mm(0)?,
                    source: self.vector_source(1)?,
                    control: control as u8,
                })));
            }
            _ => {}
        }
        let operation = match self.instruction.opcode() {
            Opcode::PSLLW
            | Opcode::PSLLD
            | Opcode::PSLLQ
            | Opcode::PSRLW
            | Opcode::PSRLD
            | Opcode::PSRLQ
            | Opcode::PSRAW
            | Opcode::PSRAD => self.vector_shift()?,
            Opcode::PABSB | Opcode::PABSW | Opcode::PABSD => self.vector_unary()?,
            Opcode::PBLENDW | Opcode::PALIGNR => self.vector_immediate_binary()?,
            _ => self.vector_binary()?,
        };
        let Operation::Vector(operation) = operation else {
            return Err(self.unsupported());
        };
        Ok(Operation::Mmx(MmxOperation::Vector(operation)))
    }

    fn mmx_move(&self) -> Result<Operation, DecodeError> {
        let width =
            if self.instruction.opcode() == Opcode::MOVQ || self.instruction.prefixes.rex_w() {
                Width::Double
            } else {
                Width::Word
            };
        if let Ok(destination) = self.mm(0) {
            if let Ok(source) = self.mm(1) {
                return Ok(Operation::Mmx(MmxOperation::Move {
                    destination,
                    source,
                }));
            }
            if self.isa == Isa::X86
                && width == Width::Double
                && !self.instruction.operand(1).is_memory()
            {
                return Err(self.unsupported());
            }
            return Ok(Operation::Mmx(MmxOperation::Load {
                destination,
                source: self.operand(1)?,
                width,
            }));
        }
        if self.isa == Isa::X86
            && width == Width::Double
            && !self.instruction.operand(0).is_memory()
        {
            return Err(self.unsupported());
        }
        Ok(Operation::Mmx(MmxOperation::Store {
            destination: self.operand(0)?,
            source: self.mm(1)?,
            width,
        }))
    }

    fn mmx_movntq(&self) -> Result<Operation, DecodeError> {
        if !self.instruction.operand(0).is_memory() {
            return Err(DecodeError::Invalid {
                isa: self.isa,
                pc: self.pc,
            });
        }
        Ok(Operation::Mmx(MmxOperation::Store {
            destination: self.operand(0)?,
            source: self.mm(1)?,
            width: Width::Double,
        }))
    }

    fn mmx_maskmovq(&self) -> Result<Operation, DecodeError> {
        if self.instruction.operand(0).is_memory() || self.instruction.operand(1).is_memory() {
            return Err(DecodeError::Invalid {
                isa: self.isa,
                pc: self.pc,
            });
        }
        Ok(Operation::Mmx(MmxOperation::MaskByteStore {
            source: self.mm(0)?,
            mask: self.mm(1)?,
            address: Address {
                base: Value::Register(Register::Gpr(7)),
                index: None,
                displacement: 0,
                address_width: self.address_width(),
                segment: self.segment(),
            },
        }))
    }

    fn mm(&self, index: u8) -> Result<u8, DecodeError> {
        match self.instruction.operand(index) {
            DecodedOperand::Register { reg } if reg.class() == RegClass::Mm && reg.num() < 8 => {
                Ok(reg.num())
            }
            _ => Err(self.unsupported()),
        }
    }
}
