//! x64整数SIMD数据操作；MMX与AVX不借此入口回退。
use super::*;
use yaxpeax_x86::long_mode::register_class;

impl X64 {
    pub(super) fn vector_shift(&self) -> Result<Operation, DecodeError> {
        let kind = match self.instruction.opcode() {
            Opcode::PSLLW => VectorShift::Lanes {
                kind: ShiftKind::Left,
                width: Width::Half,
            },
            Opcode::PSLLD => VectorShift::Lanes {
                kind: ShiftKind::Left,
                width: Width::Word,
            },
            Opcode::PSLLQ => VectorShift::Lanes {
                kind: ShiftKind::Left,
                width: Width::Double,
            },
            Opcode::PSRLW => VectorShift::Lanes {
                kind: ShiftKind::Right,
                width: Width::Half,
            },
            Opcode::PSRLD => VectorShift::Lanes {
                kind: ShiftKind::Right,
                width: Width::Word,
            },
            Opcode::PSRLQ => VectorShift::Lanes {
                kind: ShiftKind::Right,
                width: Width::Double,
            },
            Opcode::PSRAW => VectorShift::Lanes {
                kind: ShiftKind::Arithmetic,
                width: Width::Half,
            },
            Opcode::PSRAD => VectorShift::Lanes {
                kind: ShiftKind::Arithmetic,
                width: Width::Word,
            },
            Opcode::PSLLDQ => VectorShift::Bytes { left: true },
            Opcode::PSRLDQ => VectorShift::Bytes { left: false },
            _ => return Err(self.unsupported()),
        };
        let count = match self.instruction.operand(1) {
            DecodedOperand::ImmediateU8 { imm } => VectorCount::Immediate(imm),
            DecodedOperand::ImmediateI8 { imm } => VectorCount::Immediate(imm as u8),
            _ if matches!(kind, VectorShift::Bytes { .. }) => return Err(self.unsupported()),
            _ => VectorCount::Source(self.vector_source(1)?),
        };
        Ok(Operation::Vector(VectorOp::Shift {
            kind,
            destination: self.xmm(0)?,
            count,
        }))
    }

    pub(super) fn fx_state(&self) -> Result<Operation, DecodeError> {
        if !self.instruction.operand(0).is_memory() {
            return Err(self.unsupported());
        }
        Ok(Operation::X64FxState {
            restore: self.instruction.opcode() == Opcode::FXRSTOR,
            wide: self.instruction.prefixes.rex().is_some_and(|rex| rex.w()),
            address: self.address(0, true)?,
        })
    }

    pub(super) fn vector_partial_transfer(&self) -> Result<Operation, DecodeError> {
        let high = matches!(self.instruction.opcode(), Opcode::MOVHPS | Opcode::MOVHPD);
        let (direction, register, memory) = if self.instruction.operand(0).is_memory() {
            (MemoryDirection::Store, 1, 0)
        } else if self.instruction.operand(1).is_memory() {
            (MemoryDirection::Load, 0, 1)
        } else {
            return Err(self.unsupported());
        };
        Ok(Operation::Vector(VectorOp::PartialMemory {
            direction,
            register: self.xmm(register)?,
            address: self.address(memory, true)?,
            high,
        }))
    }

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

    // 指令到运算的单一译码表按编码族保留在一起，避免多处分派同一Opcode。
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
            Opcode::PMULLW => VectorBinary::Multiply(VectorMultiply::Low16),
            Opcode::PMULLD => VectorBinary::Multiply(VectorMultiply::Low32),
            Opcode::PMULHW => VectorBinary::Multiply(VectorMultiply::HighSigned16),
            Opcode::PMULHUW => VectorBinary::Multiply(VectorMultiply::HighUnsigned16),
            Opcode::PMULDQ => VectorBinary::Multiply(VectorMultiply::EvenSigned32),
            Opcode::PMULUDQ => VectorBinary::Multiply(VectorMultiply::EvenUnsigned32),
            Opcode::PMADDWD => VectorBinary::Multiply(VectorMultiply::PairAddSigned16),
            Opcode::PCMPEQB => VectorBinary::Equal(Width::Byte),
            Opcode::PCMPEQW => VectorBinary::Equal(Width::Half),
            Opcode::PCMPEQD => VectorBinary::Equal(Width::Word),
            Opcode::PCMPEQQ => VectorBinary::Equal(Width::Double),
            Opcode::PCMPGTB => VectorBinary::GreaterSigned(Width::Byte),
            Opcode::PCMPGTW => VectorBinary::GreaterSigned(Width::Half),
            Opcode::PCMPGTD => VectorBinary::GreaterSigned(Width::Word),
            Opcode::PCMPGTQ => VectorBinary::GreaterSigned(Width::Double),
            Opcode::PUNPCKLBW => VectorBinary::Interleave {
                width: Width::Byte,
                high: false,
            },
            Opcode::PUNPCKLWD => VectorBinary::Interleave {
                width: Width::Half,
                high: false,
            },
            Opcode::PUNPCKLDQ => VectorBinary::Interleave {
                width: Width::Word,
                high: false,
            },
            Opcode::PUNPCKLQDQ => VectorBinary::Interleave {
                width: Width::Double,
                high: false,
            },
            Opcode::PUNPCKHBW => VectorBinary::Interleave {
                width: Width::Byte,
                high: true,
            },
            Opcode::PUNPCKHWD => VectorBinary::Interleave {
                width: Width::Half,
                high: true,
            },
            Opcode::PUNPCKHDQ => VectorBinary::Interleave {
                width: Width::Word,
                high: true,
            },
            Opcode::PUNPCKHQDQ => VectorBinary::Interleave {
                width: Width::Double,
                high: true,
            },
            _ => return Err(self.unsupported()),
        };
        let right = self.vector_source(1)?;
        Ok(Operation::Vector(VectorOp::Binary {
            kind,
            destination,
            left: destination,
            right,
        }))
    }

    fn vector_source(&self, index: u8) -> Result<VectorSource, DecodeError> {
        Ok(if self.instruction.operand(index).is_memory() {
            VectorSource::Memory {
                address: self.address(index, true)?,
                aligned: true,
            }
        } else {
            VectorSource::Register(self.xmm(index)?)
        })
    }

    pub(super) fn vector_mask(&self) -> Result<Operation, DecodeError> {
        let width = match self.instruction.opcode() {
            Opcode::PMOVMSKB => Width::Byte,
            Opcode::MOVMSKPS => Width::Word,
            Opcode::MOVMSKPD => Width::Double,
            _ => return Err(self.unsupported()),
        };
        Ok(Operation::Vector(VectorOp::Mask {
            destination: self.destination()?,
            source: self.xmm(1)?,
            width,
        }))
    }

    pub(super) fn vector_shuffle(&self) -> Result<Operation, DecodeError> {
        let kind = match self.instruction.opcode() {
            Opcode::PSHUFD => VectorShuffle::Dwords,
            Opcode::PSHUFLW => VectorShuffle::LowWords,
            Opcode::PSHUFHW => VectorShuffle::HighWords,
            Opcode::SHUFPS => VectorShuffle::PackedSingles,
            Opcode::SHUFPD => VectorShuffle::PackedDoubles,
            _ => return Err(self.unsupported()),
        };
        let Value::Immediate(control) = self.value(2)? else {
            return Err(self.unsupported());
        };
        Ok(Operation::Vector(VectorOp::Shuffle {
            kind,
            destination: self.xmm(0)?,
            source: self.vector_source(1)?,
            control: control as u8,
        }))
    }
}
