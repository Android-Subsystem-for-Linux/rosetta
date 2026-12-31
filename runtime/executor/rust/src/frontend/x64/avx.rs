//! VEX 到共享向量语义的操作数适配；包含 128/256 位、F16C 与跨 lane 形式。
mod table;

use super::*;
use table::{VexTier, avx_legacy, is_vex_128_only, is_vex_256_only, is_vex_lig};

#[derive(Clone, Copy)]
pub(super) struct VectorEncoding {
    pub opcode: Opcode,
    pub left: u8,
    pub right: u8,
    pub immediate: Option<u8>,
    pub vex: bool,
    pub wide: bool,
    pub isa: X64Isa,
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
            || (matches!(original, Opcode::VPERMILPS | Opcode::VPERMILPD) && immediate.is_none())
            || super::fma::is_fma(original);
        let wide = vex && instruction.prefixes.vex_l() && !is_vex_lig(original);
        let inputs = count - u8::from(immediate.is_some());
        let right = if vex && inputs >= 3 { 2 } else { 1 };
        let isa = Self::required_isa(
            original,
            mapped.map(|(_, tier)| tier),
            wide,
            instruction,
            right,
        );
        Self {
            opcode: mapped.map_or(original, |(opcode, _)| opcode),
            left: u8::from(vex),
            right,
            immediate,
            vex,
            wide,
            isa,
        }
    }

    fn required_isa(
        original: Opcode,
        tier: Option<VexTier>,
        wide: bool,
        instruction: &Decoded,
        right: u8,
    ) -> X64Isa {
        if let Some(tier) = tier {
            return match tier {
                VexTier::Avx => X64Isa::Avx,
                VexTier::Avx2 => X64Isa::Avx2,
                VexTier::Avx2Wide => {
                    if wide {
                        X64Isa::Avx2
                    } else {
                        X64Isa::Avx
                    }
                }
                VexTier::Avx2Reg => {
                    if instruction.operand(right).is_memory() {
                        X64Isa::Avx
                    } else {
                        X64Isa::Avx2
                    }
                }
            };
        }
        if super::fma::is_fma(original)
            || matches!(
                original,
                Opcode::VGATHERDPS
                    | Opcode::VGATHERDPD
                    | Opcode::VGATHERQPS
                    | Opcode::VGATHERQPD
                    | Opcode::VPGATHERDD
                    | Opcode::VPGATHERDQ
                    | Opcode::VPGATHERQD
                    | Opcode::VPGATHERQQ
            )
        {
            X64Isa::Avx2
        } else if matches!(
            original,
            Opcode::VPERMILPS
                | Opcode::VPERMILPD
                | Opcode::VZEROUPPER
                | Opcode::VZEROALL
                | Opcode::XSAVE
                | Opcode::XSAVEOPT
                | Opcode::XRSTOR
                | Opcode::XGETBV
        ) {
            X64Isa::Avx
        } else {
            X64Isa::Base
        }
    }
}

impl X64 {
    pub(super) fn validate_vex(&self) -> Result<(), DecodeError> {
        let original = self.instruction.opcode();
        let vex_l = self.instruction.prefixes.vex_l();
        if (is_vex_128_only(original) && vex_l) || (is_vex_256_only(original) && !vex_l) {
            return Err(DecodeError::Invalid {
                isa: self.isa,
                pc: self.pc,
            });
        }
        Ok(())
    }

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
            return Err(DecodeError::Invalid {
                isa: self.isa,
                pc: self.pc,
            });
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
            Opcode::VCVTPH2PS => VectorPackedConvert::HalfsToSingles,
            _ => return Err(self.unsupported()),
        };
        let mut source = self.vector_source(self.vector.right)?;
        // 传统 SSE2 CVTPS2PD/CVTDQ2PD 与 VCVTPH2PS 内存操作数均不要求对齐。
        if matches!(
            kind,
            VectorPackedConvert::SinglesToDoubles
                | VectorPackedConvert::DwordsToDoubles
                | VectorPackedConvert::HalfsToSingles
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

    pub(super) fn vector_f16_pack(&self) -> Result<Operation, DecodeError> {
        let Value::Immediate(control) = self.value(self.vector_immediate()?)? else {
            return Err(self.unsupported());
        };
        let max_xmm = if self.isa == Isa::X86 { 8 } else { 16 };
        let destination = if self.instruction.operand(0).is_memory() {
            VectorDestination::Memory(self.address(0, true)?)
        } else {
            let DecodedOperand::Register { reg } = self.instruction.operand(0) else {
                return Err(self.unsupported());
            };
            if reg.class() != RegClass::X || reg.num() >= max_xmm {
                return Err(DecodeError::Invalid {
                    isa: self.isa,
                    pc: self.pc,
                });
            }
            VectorDestination::Register(reg.num())
        };
        Ok(Operation::X64Float16Pack {
            destination,
            source: self.xmm(self.vector.right)?,
            control: control as u8,
            wide: self.vector.wide,
        })
    }

    pub(super) fn vector_mask_byte_store(&self) -> Result<Operation, DecodeError> {
        let invalid = || DecodeError::Invalid {
            isa: self.isa,
            pc: self.pc,
        };
        if self.vector.vex {
            // Intel SDM：VMASKMOVDQU 要求 VEX.vvvv == 1111b，否则触发 #UD。
            let bytes = &self.raw_bytes[..usize::from(self.raw_len)];
            let vex_pos = bytes
                .iter()
                .position(|&b| matches!(b, 0xc4 | 0xc5))
                .ok_or_else(invalid)?;
            let vvvv_byte = if bytes[vex_pos] == 0xc5 {
                *bytes.get(vex_pos + 1).ok_or_else(invalid)?
            } else {
                *bytes.get(vex_pos + 2).ok_or_else(invalid)?
            };
            if vvvv_byte & 0x78 != 0x78 {
                return Err(invalid());
            }
        }
        let max_xmm = if self.isa == Isa::X86 { 8 } else { 16 };
        let xmm_only = |index: u8| -> Result<u8, DecodeError> {
            let op = self.instruction.operand(index);
            if op.is_memory() {
                return Err(invalid());
            }
            match op {
                DecodedOperand::Register { reg }
                    if reg.class() == RegClass::X && reg.num() < max_xmm =>
                {
                    Ok(reg.num())
                }
                _ => Err(self.unsupported()),
            }
        };
        let register = xmm_only(0)?;
        let mask = xmm_only(1)?;
        Ok(Operation::Vector(VectorOp::MaskMemory {
            direction: MemoryDirection::Store,
            register,
            mask,
            address: Address {
                base: Value::Register(Register::Gpr(7)),
                index: None,
                displacement: 0,
                address_width: self.address_width(),
                segment: self.segment(),
            },
            width: Width::Byte,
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
            return Err(DecodeError::Invalid {
                isa: self.isa,
                pc: self.pc,
            });
        }
        Ok(Operation::Vector(VectorOp::Broadcast {
            destination: self.xmm(0)?,
            source: self.vector_source(self.vector.right)?,
            width,
        }))
    }
}
