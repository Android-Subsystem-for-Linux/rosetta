//! VEX 到共享向量语义的操作数适配；包含128/256位与跨lane形式。
use super::*;

#[derive(Clone, Copy)]
pub(super) struct VectorEncoding {
    pub opcode: Opcode,
    pub left: u8,
    pub right: u8,
    pub immediate: Option<u8>,
    pub vex: bool,
    pub wide: bool,
}

impl VectorEncoding {
    pub fn new(instruction: &Decoded) -> Self {
        let original = instruction.opcode();
        let count = instruction.operand_count();
        let immediate = count.checked_sub(1).filter(|index| {
            matches!(
                instruction.operand(*index),
                DecodedOperand::ImmediateI8 { .. }
                    | DecodedOperand::ImmediateU8 { .. }
                    | DecodedOperand::ImmediateI16 { .. }
                    | DecodedOperand::ImmediateU16 { .. }
                    | DecodedOperand::ImmediateI32 { .. }
                    | DecodedOperand::ImmediateU32 { .. }
                    | DecodedOperand::ImmediateI64 { .. }
                    | DecodedOperand::ImmediateU64 { .. }
            )
        });
        let mapped = avx_legacy(original).filter(|_| {
            !matches!(original, Opcode::VPERMILPS | Opcode::VPERMILPD) || immediate.is_some()
        });
        let vex = mapped.is_some()
            || (matches!(original, Opcode::VPERMILPS | Opcode::VPERMILPD) && immediate.is_none());
        let wide = vex && instruction.prefixes.vex().is_some_and(|prefix| prefix.l());
        let inputs = count - u8::from(immediate.is_some());
        Self {
            opcode: mapped.unwrap_or(original),
            left: u8::from(vex),
            right: if vex && inputs >= 3 { 2 } else { 1 },
            immediate,
            vex,
            wide,
        }
    }
}

impl X64 {
    pub fn vector_immediate(&self) -> Result<u8, DecodeError> {
        self.vector.immediate.ok_or_else(|| self.unsupported())
    }

    pub(super) fn vector_operation(&self, operation: Operation) -> Operation {
        if !self.vector.vex {
            return operation;
        }
        let wide = self.vector.wide
            && !matches!(
                self.vector.opcode,
                Opcode::VEXTRACTF128 | Opcode::VEXTRACTI128
            );
        match operation {
            Operation::Vector(operation) => Operation::Vex { operation, wide },
            Operation::SimdMemory {
                direction,
                registers: SimdRegisters::Single(register),
                address: MemoryAddress::Offset(address),
                width,
                aligned,
                ..
            } => Operation::VexMemory {
                direction,
                register,
                address,
                width,
                aligned,
                wide,
            },
            other => other,
        }
    }
    pub(super) fn vector_permutation(&self) -> Result<Operation, DecodeError> {
        if matches!(self.vector.opcode, Opcode::VPERMILPS | Opcode::VPERMILPD)
            && self.vector.immediate.is_none()
        {
            return Ok(Operation::Vector(VectorOp::PermuteWithin {
                destination: self.xmm(0)?,
                source: self.xmm(self.vector.left)?,
                indices: self.vector_source(self.vector.right)?,
                width: if self.vector.opcode == Opcode::VPERMILPS {
                    Width::Word
                } else {
                    Width::Double
                },
            }));
        }
        if !self.vector.wide {
            return Err(self.unsupported());
        }
        if matches!(self.vector.opcode, Opcode::VPERMD | Opcode::VPERMPS) {
            return Ok(Operation::Vector(VectorOp::Permute32 {
                destination: self.xmm(0)?,
                indices: self.xmm(self.vector.left)?,
                source: self.vector_source(self.vector.right)?,
            }));
        }
        let Value::Immediate(control) = self.value(self.vector_immediate()?)? else {
            return Err(self.unsupported());
        };
        let control = control as u8;
        match self.vector.opcode {
            Opcode::VPERMQ | Opcode::VPERMPD => Ok(Operation::Vector(VectorOp::Permute64 {
                destination: self.xmm(0)?,
                source: self.vector_source(self.vector.right)?,
                control,
            })),
            Opcode::VPERM2F128 | Opcode::VPERM2I128 => {
                Ok(Operation::Vector(VectorOp::Permute128 {
                    destination: self.xmm(0)?,
                    left: self.xmm(self.vector.left)?,
                    right: self.vector_source(self.vector.right)?,
                    control,
                }))
            }
            Opcode::VINSERTF128 | Opcode::VINSERTI128 => {
                Ok(Operation::Vector(VectorOp::Insert128 {
                    destination: self.xmm(0)?,
                    left: self.xmm(self.vector.left)?,
                    right: self.vector_source(self.vector.right)?,
                    control,
                }))
            }
            Opcode::VEXTRACTF128 | Opcode::VEXTRACTI128 => {
                let destination = if self.instruction.operand(0).is_memory() {
                    VectorDestination::Memory(self.address(0, true)?)
                } else {
                    VectorDestination::Register(self.xmm(0)?)
                };
                Ok(Operation::Vector(VectorOp::Extract128 {
                    destination,
                    source: self.xmm(self.vector.right)?,
                    high: control & 1 != 0,
                }))
            }
            _ => Err(self.unsupported()),
        }
    }

    pub(super) fn vector_packed_convert(&self) -> Result<Operation, DecodeError> {
        let kind = match self.vector.opcode {
            Opcode::CVTDQ2PS => VectorPackedConvert::DwordsToSingles,
            Opcode::CVTPS2PD => VectorPackedConvert::SinglesToDoubles,
            Opcode::CVTDQ2PD => VectorPackedConvert::DwordsToDoubles,
            Opcode::CVTPD2PS => VectorPackedConvert::DoublesToSingles,
            _ => return Err(self.unsupported()),
        };
        let mut source = self.vector_source(self.vector.right)?;
        // 传统 SSE2 CVTPS2PD/CVTDQ2PD 仅读 64 位内存，按 Intel SDM 不要求 16B/8B 对齐。
        if matches!(
            kind,
            VectorPackedConvert::SinglesToDoubles | VectorPackedConvert::DwordsToDoubles
        ) && let VectorSource::Memory { aligned, .. } = &mut source
        {
            *aligned = false;
        }
        Ok(Operation::Vector(VectorOp::PackedConvert {
            destination: self.xmm(0)?,
            source,
            kind,
        }))
    }

    pub(super) fn vector_mask_memory(&self) -> Result<Operation, DecodeError> {
        let direction = if self.instruction.operand(0).is_memory() {
            MemoryDirection::Store
        } else {
            MemoryDirection::Load
        };
        let width = match self.vector.opcode {
            Opcode::VMASKMOVPS | Opcode::VPMASKMOVD => Width::Word,
            Opcode::VMASKMOVPD | Opcode::VPMASKMOVQ => Width::Double,
            _ => return Err(self.unsupported()),
        };
        let memory = if direction == MemoryDirection::Store {
            0
        } else {
            self.vector.right
        };
        Ok(Operation::Vector(VectorOp::MaskMemory {
            direction,
            register: if direction == MemoryDirection::Load {
                self.xmm(0)?
            } else {
                self.xmm(self.vector.right)?
            },
            mask: self.xmm(self.vector.left)?,
            address: self.address(memory, true)?,
            width,
        }))
    }

    pub(super) fn vector_duplicate(&self) -> Result<Operation, DecodeError> {
        let kind = match self.vector.opcode {
            Opcode::MOVDDUP => VectorDuplicate::LowDoubles,
            Opcode::MOVSHDUP => VectorDuplicate::OddWords,
            Opcode::MOVSLDUP => VectorDuplicate::EvenWords,
            _ => return Err(self.unsupported()),
        };
        let mut source = self.vector_source(self.vector.right)?;
        if kind == VectorDuplicate::LowDoubles
            && let VectorSource::Memory { aligned, .. } = &mut source
        {
            *aligned = false;
        }
        Ok(Operation::Vector(VectorOp::Duplicate {
            destination: self.xmm(0)?,
            source,
            kind,
        }))
    }

    pub(super) fn vector_broadcast(&self) -> Result<Operation, DecodeError> {
        let width = match self.vector.opcode {
            Opcode::VBROADCASTSS | Opcode::VPBROADCASTD => SimdWidth::Word,
            Opcode::VBROADCASTSD | Opcode::VPBROADCASTQ => SimdWidth::Double,
            Opcode::VBROADCASTF128 | Opcode::VBROADCASTI128 => SimdWidth::Quad,
            Opcode::VPBROADCASTB => SimdWidth::Byte,
            Opcode::VPBROADCASTW => SimdWidth::Half,
            _ => return Err(self.unsupported()),
        };
        if matches!(
            self.vector.opcode,
            Opcode::VBROADCASTF128 | Opcode::VBROADCASTI128
        ) && (!self.vector.wide || !self.instruction.operand(self.vector.right).is_memory())
        {
            return Err(self.unsupported());
        }
        Ok(Operation::Vector(VectorOp::Broadcast {
            destination: self.xmm(0)?,
            source: self.vector_source(self.vector.right)?,
            width,
        }))
    }
}

fn avx_legacy(opcode: Opcode) -> Option<Opcode> {
    Some(match opcode {
        Opcode::VMOVSS => Opcode::MOVSS,
        Opcode::VMOVSD => Opcode::MOVSD,
        Opcode::VMOVDDUP => Opcode::MOVDDUP,
        Opcode::VMOVSHDUP => Opcode::MOVSHDUP,
        Opcode::VMOVSLDUP => Opcode::MOVSLDUP,
        Opcode::VBROADCASTSS => Opcode::VBROADCASTSS,
        Opcode::VBROADCASTSD => Opcode::VBROADCASTSD,
        Opcode::VBROADCASTF128 => Opcode::VBROADCASTF128,
        Opcode::VBROADCASTI128 => Opcode::VBROADCASTI128,
        Opcode::VPBROADCASTB => Opcode::VPBROADCASTB,
        Opcode::VPBROADCASTW => Opcode::VPBROADCASTW,
        Opcode::VPBROADCASTD => Opcode::VPBROADCASTD,
        Opcode::VPBROADCASTQ => Opcode::VPBROADCASTQ,
        Opcode::VPERM2F128 => Opcode::VPERM2F128,
        Opcode::VPERMQ => Opcode::VPERMQ,
        Opcode::VPERMPD => Opcode::VPERMPD,
        Opcode::VPERMD => Opcode::VPERMD,
        Opcode::VPERMPS => Opcode::VPERMPS,
        Opcode::VPERM2I128 => Opcode::VPERM2I128,
        Opcode::VINSERTF128 => Opcode::VINSERTF128,
        Opcode::VINSERTI128 => Opcode::VINSERTI128,
        Opcode::VEXTRACTF128 => Opcode::VEXTRACTF128,
        Opcode::VEXTRACTI128 => Opcode::VEXTRACTI128,
        Opcode::VCVTSS2SD => Opcode::CVTSS2SD,
        Opcode::VCVTSD2SS => Opcode::CVTSD2SS,
        Opcode::VCVTSI2SS => Opcode::CVTSI2SS,
        Opcode::VCVTSI2SD => Opcode::CVTSI2SD,
        Opcode::VCVTSD2SI => Opcode::CVTSD2SI,
        Opcode::VCVTSS2SI => Opcode::CVTSS2SI,
        Opcode::VCVTTSD2SI => Opcode::CVTTSD2SI,
        Opcode::VCVTTSS2SI => Opcode::CVTTSS2SI,
        Opcode::VCVTPS2DQ => Opcode::CVTPS2DQ,
        Opcode::VCVTPD2DQ => Opcode::CVTPD2DQ,
        Opcode::VCVTTPD2DQ => Opcode::CVTTPD2DQ,
        Opcode::VCVTDQ2PS => Opcode::CVTDQ2PS,
        Opcode::VCVTPS2PD => Opcode::CVTPS2PD,
        Opcode::VCVTPD2PS => Opcode::CVTPD2PS,
        Opcode::VCVTDQ2PD => Opcode::CVTDQ2PD,
        Opcode::VCVTTPS2DQ => Opcode::CVTTPS2DQ,
        Opcode::VUCOMISS => Opcode::UCOMISS,
        Opcode::VUCOMISD => Opcode::UCOMISD,
        Opcode::VCOMISS => Opcode::COMISS,
        Opcode::VCOMISD => Opcode::COMISD,
        Opcode::VCMPSS => Opcode::CMPSS,
        Opcode::VCMPSD => Opcode::CMPSD,
        Opcode::VCMPPS => Opcode::CMPPS,
        Opcode::VCMPPD => Opcode::CMPPD,
        Opcode::VMINSS => Opcode::MINSS,
        Opcode::VMINSD => Opcode::MINSD,
        Opcode::VMINPS => Opcode::MINPS,
        Opcode::VMINPD => Opcode::MINPD,
        Opcode::VMAXSS => Opcode::MAXSS,
        Opcode::VMAXSD => Opcode::MAXSD,
        Opcode::VMAXPS => Opcode::MAXPS,
        Opcode::VMAXPD => Opcode::MAXPD,
        Opcode::VMOVLPS => Opcode::MOVLPS,
        Opcode::VMOVHPS => Opcode::MOVHPS,
        Opcode::VMOVLPD => Opcode::MOVLPD,
        Opcode::VMOVHPD => Opcode::MOVHPD,
        Opcode::VMOVLHPS => Opcode::MOVLHPS,
        Opcode::VMOVHLPS => Opcode::MOVHLPS,
        Opcode::VMOVDQA => Opcode::MOVDQA,
        Opcode::VMOVDQU => Opcode::MOVDQU,
        Opcode::VMOVAPS => Opcode::MOVAPS,
        Opcode::VMOVUPS => Opcode::MOVUPS,
        Opcode::VMOVNTDQ => Opcode::MOVNTDQ,
        Opcode::VMOVNTDQA => Opcode::MOVNTDQA,
        Opcode::VMOVNTPS => Opcode::MOVNTPS,
        Opcode::VMOVNTPD => Opcode::MOVNTPD,
        Opcode::VMOVAPD => Opcode::MOVAPD,
        Opcode::VMOVUPD => Opcode::MOVUPD,
        Opcode::VMOVD => Opcode::MOVD,
        Opcode::VMOVQ => Opcode::MOVQ,
        Opcode::VPMOVMSKB => Opcode::PMOVMSKB,
        Opcode::VMOVMSKPS => Opcode::MOVMSKPS,
        Opcode::VMOVMSKPD => Opcode::MOVMSKPD,
        Opcode::VPSHUFD | Opcode::VPERMILPS => Opcode::PSHUFD,
        Opcode::VPSHUFHW => Opcode::PSHUFHW,
        Opcode::VPSHUFLW => Opcode::PSHUFLW,
        Opcode::VSHUFPS => Opcode::SHUFPS,
        Opcode::VSHUFPD => Opcode::SHUFPD,
        Opcode::VPERMILPD => Opcode::VPERMILPD,
        Opcode::VPSLLW => Opcode::PSLLW,
        Opcode::VPSLLD => Opcode::PSLLD,
        Opcode::VPSLLQ => Opcode::PSLLQ,
        Opcode::VPSRLW => Opcode::PSRLW,
        Opcode::VPSRLD => Opcode::PSRLD,
        Opcode::VPSRLQ => Opcode::PSRLQ,
        Opcode::VPSRAW => Opcode::PSRAW,
        Opcode::VPSRAD => Opcode::PSRAD,
        Opcode::VPSLLDQ => Opcode::PSLLDQ,
        Opcode::VPSLLVD => Opcode::VPSLLVD,
        Opcode::VPSLLVQ => Opcode::VPSLLVQ,
        Opcode::VPSRLVD => Opcode::VPSRLVD,
        Opcode::VPSRLVQ => Opcode::VPSRLVQ,
        Opcode::VPSRAVD => Opcode::VPSRAVD,
        Opcode::VPSRLDQ => Opcode::PSRLDQ,
        Opcode::VPAND => Opcode::PAND,
        Opcode::VPANDN => Opcode::PANDN,
        Opcode::VPOR => Opcode::POR,
        Opcode::VPXOR => Opcode::PXOR,
        Opcode::VANDPS => Opcode::ANDPS,
        Opcode::VANDPD => Opcode::ANDPD,
        Opcode::VANDNPS => Opcode::ANDNPS,
        Opcode::VANDNPD => Opcode::ANDNPD,
        Opcode::VORPS => Opcode::ORPS,
        Opcode::VORPD => Opcode::ORPD,
        Opcode::VXORPS => Opcode::XORPS,
        Opcode::VXORPD => Opcode::XORPD,
        Opcode::VPADDB => Opcode::PADDB,
        Opcode::VPADDW => Opcode::PADDW,
        Opcode::VPADDD => Opcode::PADDD,
        Opcode::VPADDQ => Opcode::PADDQ,
        Opcode::VPSUBB => Opcode::PSUBB,
        Opcode::VPSUBW => Opcode::PSUBW,
        Opcode::VPSUBD => Opcode::PSUBD,
        Opcode::VPSUBQ => Opcode::PSUBQ,
        Opcode::VPMULLW => Opcode::PMULLW,
        Opcode::VPMULLD => Opcode::PMULLD,
        Opcode::VPMULHW => Opcode::PMULHW,
        Opcode::VPMULHUW => Opcode::PMULHUW,
        Opcode::VPMULDQ => Opcode::PMULDQ,
        Opcode::VPMULUDQ => Opcode::PMULUDQ,
        Opcode::VPMADDWD => Opcode::PMADDWD,
        Opcode::VPCMPEQB => Opcode::PCMPEQB,
        Opcode::VPCMPEQW => Opcode::PCMPEQW,
        Opcode::VPCMPEQD => Opcode::PCMPEQD,
        Opcode::VPCMPEQQ => Opcode::PCMPEQQ,
        Opcode::VPCMPGTB => Opcode::PCMPGTB,
        Opcode::VPCMPGTW => Opcode::PCMPGTW,
        Opcode::VPCMPGTD => Opcode::PCMPGTD,
        Opcode::VPCMPGTQ => Opcode::PCMPGTQ,
        Opcode::VPUNPCKLBW => Opcode::PUNPCKLBW,
        Opcode::VPUNPCKLWD => Opcode::PUNPCKLWD,
        Opcode::VPUNPCKLDQ => Opcode::PUNPCKLDQ,
        Opcode::VPUNPCKLQDQ => Opcode::PUNPCKLQDQ,
        Opcode::VPUNPCKHBW => Opcode::PUNPCKHBW,
        Opcode::VPUNPCKHWD => Opcode::PUNPCKHWD,
        Opcode::VPUNPCKHDQ => Opcode::PUNPCKHDQ,
        Opcode::VPUNPCKHQDQ => Opcode::PUNPCKHQDQ,
        Opcode::VPSHUFB => Opcode::PSHUFB,
        Opcode::VPHADDW => Opcode::PHADDW,
        Opcode::VPHADDD => Opcode::PHADDD,
        Opcode::VPHADDSW => Opcode::PHADDSW,
        Opcode::VPHSUBW => Opcode::PHSUBW,
        Opcode::VPHSUBD => Opcode::PHSUBD,
        Opcode::VPHSUBSW => Opcode::PHSUBSW,
        Opcode::VPMADDUBSW => Opcode::PMADDUBSW,
        Opcode::VPSIGNB => Opcode::PSIGNB,
        Opcode::VPSIGNW => Opcode::PSIGNW,
        Opcode::VPSIGND => Opcode::PSIGND,
        Opcode::VPMULHRSW => Opcode::PMULHRSW,
        Opcode::VPACKSSWB => Opcode::PACKSSWB,
        Opcode::VPACKSSDW => Opcode::PACKSSDW,
        Opcode::VPACKUSWB => Opcode::PACKUSWB,
        Opcode::VPACKUSDW => Opcode::PACKUSDW,
        Opcode::VPADDUSB => Opcode::PADDUSB,
        Opcode::VPADDUSW => Opcode::PADDUSW,
        Opcode::VPSUBUSB => Opcode::PSUBUSB,
        Opcode::VPSUBUSW => Opcode::PSUBUSW,
        Opcode::VPADDSB => Opcode::PADDSB,
        Opcode::VPADDSW => Opcode::PADDSW,
        Opcode::VPSUBSB => Opcode::PSUBSB,
        Opcode::VPSUBSW => Opcode::PSUBSW,
        Opcode::VPAVGB => Opcode::PAVGB,
        Opcode::VPAVGW => Opcode::PAVGW,
        Opcode::VPSADBW => Opcode::PSADBW,
        Opcode::VUNPCKLPS => Opcode::UNPCKLPS,
        Opcode::VUNPCKHPS => Opcode::UNPCKHPS,
        Opcode::VUNPCKLPD => Opcode::UNPCKLPD,
        Opcode::VUNPCKHPD => Opcode::UNPCKHPD,
        Opcode::VPMINSB => Opcode::PMINSB,
        Opcode::VPMINSW => Opcode::PMINSW,
        Opcode::VPMINSD => Opcode::PMINSD,
        Opcode::VPMINUB => Opcode::PMINUB,
        Opcode::VPMINUW => Opcode::PMINUW,
        Opcode::VPMINUD => Opcode::PMINUD,
        Opcode::VPMAXSB => Opcode::PMAXSB,
        Opcode::VPMAXSW => Opcode::PMAXSW,
        Opcode::VPMAXSD => Opcode::PMAXSD,
        Opcode::VPMAXUB => Opcode::PMAXUB,
        Opcode::VPMAXUW => Opcode::PMAXUW,
        Opcode::VPMAXUD => Opcode::PMAXUD,
        Opcode::VBLENDVPS => Opcode::BLENDVPS,
        Opcode::VBLENDVPD => Opcode::BLENDVPD,
        Opcode::VBLENDPS => Opcode::BLENDPS,
        Opcode::VBLENDPD => Opcode::BLENDPD,
        Opcode::VPBLENDD => Opcode::VPBLENDD,
        Opcode::VPBLENDVB => Opcode::PBLENDVB,
        Opcode::VADDPS => Opcode::ADDPS,
        Opcode::VADDPD => Opcode::ADDPD,
        Opcode::VADDSS => Opcode::ADDSS,
        Opcode::VADDSD => Opcode::ADDSD,
        Opcode::VSUBPS => Opcode::SUBPS,
        Opcode::VSUBPD => Opcode::SUBPD,
        Opcode::VSUBSS => Opcode::SUBSS,
        Opcode::VSUBSD => Opcode::SUBSD,
        Opcode::VMULPS => Opcode::MULPS,
        Opcode::VMULPD => Opcode::MULPD,
        Opcode::VMULSS => Opcode::MULSS,
        Opcode::VMULSD => Opcode::MULSD,
        Opcode::VDIVPS => Opcode::DIVPS,
        Opcode::VDIVPD => Opcode::DIVPD,
        Opcode::VDIVSS => Opcode::DIVSS,
        Opcode::VDIVSD => Opcode::DIVSD,
        Opcode::VHADDPS => Opcode::HADDPS,
        Opcode::VHADDPD => Opcode::HADDPD,
        Opcode::VHSUBPS => Opcode::HSUBPS,
        Opcode::VHSUBPD => Opcode::HSUBPD,
        Opcode::VADDSUBPS => Opcode::ADDSUBPS,
        Opcode::VADDSUBPD => Opcode::ADDSUBPD,
        Opcode::VPTEST => Opcode::PTEST,
        Opcode::VTESTPS => Opcode::VTESTPS,
        Opcode::VTESTPD => Opcode::VTESTPD,
        Opcode::VROUNDPS => Opcode::ROUNDPS,
        Opcode::VROUNDPD => Opcode::ROUNDPD,
        Opcode::VROUNDSS => Opcode::ROUNDSS,
        Opcode::VROUNDSD => Opcode::ROUNDSD,
        Opcode::VDPPS => Opcode::DPPS,
        Opcode::VPINSRB => Opcode::PINSRB,
        Opcode::VPINSRW => Opcode::PINSRW,
        Opcode::VPINSRD => Opcode::PINSRD,
        Opcode::VPINSRQ => Opcode::PINSRQ,
        Opcode::VPEXTRB => Opcode::PEXTRB,
        Opcode::VPEXTRW => Opcode::PEXTRW,
        Opcode::VPEXTRD => Opcode::PEXTRD,
        Opcode::VPEXTRQ => Opcode::PEXTRQ,
        Opcode::VSQRTPS => Opcode::SQRTPS,
        Opcode::VSQRTPD => Opcode::SQRTPD,
        Opcode::VSQRTSS => Opcode::SQRTSS,
        Opcode::VSQRTSD => Opcode::SQRTSD,
        Opcode::VRCPPS => Opcode::RCPPS,
        Opcode::VPBLENDW => Opcode::PBLENDW,
        Opcode::VPALIGNR => Opcode::PALIGNR,
        Opcode::VPMOVSXBW => Opcode::PMOVSXBW,
        Opcode::VPMOVSXBD => Opcode::PMOVSXBD,
        Opcode::VPMOVSXBQ => Opcode::PMOVSXBQ,
        Opcode::VPMOVSXWD => Opcode::PMOVSXWD,
        Opcode::VPMOVSXWQ => Opcode::PMOVSXWQ,
        Opcode::VPMOVSXDQ => Opcode::PMOVSXDQ,
        Opcode::VMASKMOVPS => Opcode::VMASKMOVPS,
        Opcode::VMASKMOVPD => Opcode::VMASKMOVPD,
        Opcode::VPMASKMOVD => Opcode::VPMASKMOVD,
        Opcode::VPMASKMOVQ => Opcode::VPMASKMOVQ,
        Opcode::VPMOVZXBW => Opcode::PMOVZXBW,
        Opcode::VPMOVZXBD => Opcode::PMOVZXBD,
        Opcode::VPMOVZXBQ => Opcode::PMOVZXBQ,
        Opcode::VPMOVZXWD => Opcode::PMOVZXWD,
        Opcode::VPMOVZXWQ => Opcode::PMOVZXWQ,
        Opcode::VPMOVZXDQ => Opcode::PMOVZXDQ,
        Opcode::VPABSB => Opcode::PABSB,
        Opcode::VPABSW => Opcode::PABSW,
        Opcode::VPABSD => Opcode::PABSD,
        _ => return None,
    })
}
