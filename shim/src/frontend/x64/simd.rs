//! SSE/SSE2位搬运、逻辑和逐lane整数操作；MMX与AVX不借此入口回退。
use super::*;
use yaxpeax_x86::long_mode::register_class;

impl X64 {
    fn xmm(&self, index: u8) -> Result<u8, DecodeError> {
        match self.instruction.operand(index) {
            DecodedOperand::Register { reg }
                if reg.class() == register_class::X && reg.num() < 16 =>
            {
                Ok(reg.num())
            }
            _ => Err(self.unsupported()),
        }
    }

    pub(super) fn vector_transfer(&self) -> Result<Operation, DecodeError> {
        let aligned = matches!(
            self.instruction.opcode(),
            Opcode::MOVDQA | Opcode::MOVAPS | Opcode::MOVAPD
        );
        if self.instruction.operand(0).is_memory() {
            self.vector_memory(MemoryDirection::Store, 1, 0, SimdWidth::Quad, aligned)
        } else if self.instruction.operand(1).is_memory() {
            self.vector_memory(MemoryDirection::Load, 0, 1, SimdWidth::Quad, aligned)
        } else {
            Ok(Operation::Vector(VectorOp::Move {
                destination: self.xmm(0)?,
                source: self.xmm(1)?,
                width: SimdWidth::Quad,
            }))
        }
    }

    fn vector_memory(
        &self,
        direction: MemoryDirection,
        register: u8,
        memory: u8,
        width: SimdWidth,
        aligned: bool,
    ) -> Result<Operation, DecodeError> {
        Ok(Operation::SimdMemory {
            direction,
            registers: SimdRegisters::Single(self.xmm(register)?),
            address: MemoryAddress::Offset(self.address(memory, true)?),
            width,
            ordering: Ordering::X64Tso,
            aligned,
        })
    }

    pub(super) fn vector_scalar(&self) -> Result<Operation, DecodeError> {
        let xmm_destination = matches!(self.instruction.operand(0), DecodedOperand::Register { reg } if reg.class() == register_class::X);
        let xmm_source = matches!(self.instruction.operand(1), DecodedOperand::Register { reg } if reg.class() == register_class::X);
        let rex_w = self.instruction.prefixes.rex().is_some_and(|rex| rex.w());
        // yaxpeax 2.2把66 0F 6E固定译成MOVQ/r64；该形式实际由REX.W选32/64位。
        // F3 0F 7E及66 0F D6是另一组固定64位形式，不能一并缩为32位。
        let wide = if xmm_destination && !xmm_source && !self.instruction.prefixes.rep() {
            rex_w
        } else {
            self.instruction.opcode() == Opcode::MOVQ || rex_w
        };
        let (width, vector_width) = if wide {
            (Width::Double, SimdWidth::Double)
        } else {
            (Width::Word, SimdWidth::Word)
        };
        if self.instruction.operand(0).is_memory() {
            return self.vector_memory(MemoryDirection::Store, 1, 0, vector_width, false);
        }
        if self.instruction.operand(1).is_memory() {
            return self.vector_memory(MemoryDirection::Load, 0, 1, vector_width, false);
        }
        if xmm_destination {
            let destination = self.xmm(0)?;
            if xmm_source {
                let source = self.xmm(1)?;
                return Ok(Operation::Vector(VectorOp::Move {
                    destination,
                    source,
                    width: vector_width,
                }));
            }
            let Value::Register(source) = self.value(1)? else {
                return Err(self.unsupported());
            };
            Ok(Operation::Vector(VectorOp::FromGeneral {
                destination,
                source,
                width,
            }))
        } else {
            Ok(Operation::Vector(VectorOp::ToGeneral {
                destination: self.destination()?,
                source: self.xmm(1)?,
                width,
            }))
        }
    }

    pub(super) fn vector_binary(&self) -> Result<Operation, DecodeError> {
        let destination = self.xmm(0)?;
        let kind = match self.instruction.opcode() {
            Opcode::PAND | Opcode::ANDPS | Opcode::ANDPD => VectorBinary::And,
            Opcode::PANDN | Opcode::ANDNPS | Opcode::ANDNPD => VectorBinary::AndNot,
            Opcode::POR | Opcode::ORPS | Opcode::ORPD => VectorBinary::Or,
            Opcode::PXOR | Opcode::XORPS | Opcode::XORPD => VectorBinary::Xor,
            Opcode::PADDB => VectorBinary::Add(Width::Byte),
            Opcode::PADDW => VectorBinary::Add(Width::Half),
            Opcode::PADDD => VectorBinary::Add(Width::Word),
            Opcode::PADDQ => VectorBinary::Add(Width::Double),
            Opcode::PSUBB => VectorBinary::Sub(Width::Byte),
            Opcode::PSUBW => VectorBinary::Sub(Width::Half),
            Opcode::PSUBD => VectorBinary::Sub(Width::Word),
            Opcode::PSUBQ => VectorBinary::Sub(Width::Double),
            _ => return Err(self.unsupported()),
        };
        let right = if self.instruction.operand(1).is_memory() {
            VectorSource::Memory {
                address: self.address(1, true)?,
                aligned: true,
            }
        } else {
            VectorSource::Register(self.xmm(1)?)
        };
        Ok(Operation::Vector(VectorOp::Binary {
            kind,
            destination,
            left: destination,
            right,
        }))
    }
}
