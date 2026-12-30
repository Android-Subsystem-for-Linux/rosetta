//! x64 打包整数/位运算、选择、测试、零/符号扩展与立即数混合译码。
use super::super::*;

impl X64 {
    pub(in crate::frontend::x64) fn vector_select(&self) -> Result<Operation, DecodeError> {
        let width = match self.vector.opcode {
            Opcode::PBLENDVB => Width::Byte,
            Opcode::BLENDVPS => Width::Word,
            Opcode::BLENDVPD => Width::Double,
            _ => return Err(self.unsupported()),
        };
        let mask = if self.vector.vex { self.xmm(3)? } else { 0 };
        Ok(Operation::Vector(VectorOp::Select {
            destination: self.xmm(0)?,
            left: self.xmm(self.vector.left)?,
            right: self.vector_source(self.vector.right)?,
            mask,
            width,
        }))
    }

    pub(in crate::frontend::x64) fn vector_test(&self) -> Result<Operation, DecodeError> {
        let sign_width = match self.vector.opcode {
            Opcode::PTEST => None,
            Opcode::VTESTPS => Some(Width::Word),
            Opcode::VTESTPD => Some(Width::Double),
            _ => return Err(self.unsupported()),
        };
        Ok(Operation::Vector(VectorOp::Test {
            left: self.xmm(0)?,
            right: self.vector_source(self.vector.right)?,
            sign_width,
        }))
    }

    pub(in crate::frontend::x64) fn vector_widen(&self) -> Result<Operation, DecodeError> {
        let signed = matches!(
            self.vector.opcode,
            Opcode::PMOVSXBW
                | Opcode::PMOVSXBD
                | Opcode::PMOVSXBQ
                | Opcode::PMOVSXWD
                | Opcode::PMOVSXWQ
                | Opcode::PMOVSXDQ
        );
        let (from, to) = match self.vector.opcode {
            Opcode::PMOVSXBW | Opcode::PMOVZXBW => (Width::Byte, Width::Half),
            Opcode::PMOVSXBD | Opcode::PMOVZXBD => (Width::Byte, Width::Word),
            Opcode::PMOVSXBQ | Opcode::PMOVZXBQ => (Width::Byte, Width::Double),
            Opcode::PMOVSXWD | Opcode::PMOVZXWD => (Width::Half, Width::Word),
            Opcode::PMOVSXWQ | Opcode::PMOVZXWQ => (Width::Half, Width::Double),
            Opcode::PMOVSXDQ | Opcode::PMOVZXDQ => (Width::Word, Width::Double),
            _ => return Err(self.unsupported()),
        };
        let source = if self.instruction.operand(self.vector.right).is_memory() {
            VectorSource::Memory {
                address: self.address(self.vector.right, true)?,
                aligned: false,
            }
        } else {
            VectorSource::Register(self.xmm(self.vector.right)?)
        };
        Ok(Operation::Vector(VectorOp::Widen {
            destination: self.xmm(0)?,
            source,
            from,
            to,
            signed,
        }))
    }

    pub(in crate::frontend::x64) fn vector_immediate_binary(
        &self,
    ) -> Result<Operation, DecodeError> {
        let Value::Immediate(control) = self.value(self.vector_immediate()?)? else {
            return Err(self.unsupported());
        };
        let kind = match self.vector.opcode {
            Opcode::PBLENDW => VectorBinary::BlendImmediate {
                width: Width::Half,
                control: control as u8,
            },
            Opcode::BLENDPS | Opcode::VPBLENDD => VectorBinary::BlendImmediate {
                width: Width::Word,
                control: control as u8,
            },
            Opcode::BLENDPD => VectorBinary::BlendImmediate {
                width: Width::Double,
                control: control as u8,
            },
            Opcode::PALIGNR => VectorBinary::Align(control as u8),
            Opcode::MPSADBW => VectorBinary::MultipleSumAbsoluteDifference(control as u8),
            _ => return Err(self.unsupported()),
        };
        Ok(Operation::Vector(VectorOp::Binary {
            kind,
            destination: self.xmm(0)?,
            left: self.xmm(self.vector.left)?,
            right: self.vector_source(self.vector.right)?,
        }))
    }

    pub(in crate::frontend::x64) fn vector_unary(&self) -> Result<Operation, DecodeError> {
        let kind = match self.vector.opcode {
            Opcode::PABSB => VectorUnary::Abs(Width::Byte),
            Opcode::PABSW => VectorUnary::Abs(Width::Half),
            Opcode::PABSD => VectorUnary::Abs(Width::Word),
            Opcode::PHMINPOSUW => VectorUnary::HorizontalMinPosUnsigned16,
            _ => return Err(self.unsupported()),
        };
        Ok(Operation::Vector(VectorOp::Unary {
            kind,
            destination: self.xmm(0)?,
            source: self.vector_source(self.vector.right)?,
        }))
    }

    pub(in crate::frontend::x64) fn vector_binary(&self) -> Result<Operation, DecodeError> {
        let destination = self.xmm(0)?;
        let kind = match self.vector.opcode {
            Opcode::PAND | Opcode::ANDPS | Opcode::ANDPD => VectorBinary::And,
            Opcode::PANDN | Opcode::ANDNPS | Opcode::ANDNPD => VectorBinary::AndNot,
            Opcode::POR | Opcode::ORPS | Opcode::ORPD => VectorBinary::Or,
            Opcode::PXOR | Opcode::XORPS | Opcode::XORPD => VectorBinary::Xor,
            Opcode::PSHUFB => VectorBinary::ShuffleBytes,
            Opcode::PACKSSWB => VectorBinary::Pack {
                to: Width::Byte,
                unsigned: false,
            },
            Opcode::PACKSSDW => VectorBinary::Pack {
                to: Width::Half,
                unsigned: false,
            },
            Opcode::PACKUSWB => VectorBinary::Pack {
                to: Width::Byte,
                unsigned: true,
            },
            Opcode::PACKUSDW => VectorBinary::Pack {
                to: Width::Half,
                unsigned: true,
            },
            Opcode::PADDUSB => VectorBinary::Saturating {
                width: Width::Byte,
                signed: false,
                subtract: false,
            },
            Opcode::PADDUSW => VectorBinary::Saturating {
                width: Width::Half,
                signed: false,
                subtract: false,
            },
            Opcode::PSUBUSB => VectorBinary::Saturating {
                width: Width::Byte,
                signed: false,
                subtract: true,
            },
            Opcode::PSUBUSW => VectorBinary::Saturating {
                width: Width::Half,
                signed: false,
                subtract: true,
            },
            Opcode::PADDSB => VectorBinary::Saturating {
                width: Width::Byte,
                signed: true,
                subtract: false,
            },
            Opcode::PADDSW => VectorBinary::Saturating {
                width: Width::Half,
                signed: true,
                subtract: false,
            },
            Opcode::PSUBSB => VectorBinary::Saturating {
                width: Width::Byte,
                signed: true,
                subtract: true,
            },
            Opcode::PSUBSW => VectorBinary::Saturating {
                width: Width::Half,
                signed: true,
                subtract: true,
            },
            Opcode::PAVGB => VectorBinary::RoundedAverage(Width::Byte),
            Opcode::PAVGW => VectorBinary::RoundedAverage(Width::Half),
            Opcode::PSADBW => VectorBinary::SumAbsoluteDifference,
            Opcode::UNPCKLPS | Opcode::PUNPCKLDQ => VectorBinary::Interleave {
                width: Width::Word,
                high: false,
            },
            Opcode::UNPCKHPS | Opcode::PUNPCKHDQ => VectorBinary::Interleave {
                width: Width::Word,
                high: true,
            },
            Opcode::UNPCKLPD | Opcode::PUNPCKLQDQ => VectorBinary::Interleave {
                width: Width::Double,
                high: false,
            },
            Opcode::UNPCKHPD | Opcode::PUNPCKHQDQ => VectorBinary::Interleave {
                width: Width::Double,
                high: true,
            },
            Opcode::PMINSB => VectorBinary::LaneMinMax {
                width: Width::Byte,
                signed: true,
                maximum: false,
            },
            Opcode::PMINSW => VectorBinary::LaneMinMax {
                width: Width::Half,
                signed: true,
                maximum: false,
            },
            Opcode::PMINSD => VectorBinary::LaneMinMax {
                width: Width::Word,
                signed: true,
                maximum: false,
            },
            Opcode::PMINUB => VectorBinary::LaneMinMax {
                width: Width::Byte,
                signed: false,
                maximum: false,
            },
            Opcode::PMINUW => VectorBinary::LaneMinMax {
                width: Width::Half,
                signed: false,
                maximum: false,
            },
            Opcode::PMINUD => VectorBinary::LaneMinMax {
                width: Width::Word,
                signed: false,
                maximum: false,
            },
            Opcode::PMAXSB => VectorBinary::LaneMinMax {
                width: Width::Byte,
                signed: true,
                maximum: true,
            },
            Opcode::PMAXSW => VectorBinary::LaneMinMax {
                width: Width::Half,
                signed: true,
                maximum: true,
            },
            Opcode::PMAXSD => VectorBinary::LaneMinMax {
                width: Width::Word,
                signed: true,
                maximum: true,
            },
            Opcode::PMAXUB => VectorBinary::LaneMinMax {
                width: Width::Byte,
                signed: false,
                maximum: true,
            },
            Opcode::PMAXUW => VectorBinary::LaneMinMax {
                width: Width::Half,
                signed: false,
                maximum: true,
            },
            Opcode::PMAXUD => VectorBinary::LaneMinMax {
                width: Width::Word,
                signed: false,
                maximum: true,
            },
            Opcode::PHADDW => VectorBinary::Horizontal {
                width: Width::Half,
                subtract: false,
                saturating: false,
            },
            Opcode::PHADDD => VectorBinary::Horizontal {
                width: Width::Word,
                subtract: false,
                saturating: false,
            },
            Opcode::PHADDSW => VectorBinary::Horizontal {
                width: Width::Half,
                subtract: false,
                saturating: true,
            },
            Opcode::PHSUBW => VectorBinary::Horizontal {
                width: Width::Half,
                subtract: true,
                saturating: false,
            },
            Opcode::PHSUBD => VectorBinary::Horizontal {
                width: Width::Word,
                subtract: true,
                saturating: false,
            },
            Opcode::PHSUBSW => VectorBinary::Horizontal {
                width: Width::Half,
                subtract: true,
                saturating: true,
            },
            Opcode::PSIGNB => VectorBinary::Sign(Width::Byte),
            Opcode::PSIGNW => VectorBinary::Sign(Width::Half),
            Opcode::PSIGND => VectorBinary::Sign(Width::Word),
            Opcode::PMULHRSW => VectorBinary::Multiply(VectorMultiply::RoundedHighSigned16),
            Opcode::PMADDUBSW => {
                VectorBinary::Multiply(VectorMultiply::PairAddUnsignedSigned8Saturating)
            }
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
            Opcode::PUNPCKHBW => VectorBinary::Interleave {
                width: Width::Byte,
                high: true,
            },
            Opcode::PUNPCKHWD => VectorBinary::Interleave {
                width: Width::Half,
                high: true,
            },
            _ => return Err(self.unsupported()),
        };
        let right = self.vector_source(self.vector.right)?;
        Ok(Operation::Vector(VectorOp::Binary {
            kind,
            destination,
            left: self.xmm(self.vector.left)?,
            right,
        }))
    }
}
