//! 地址、虚拟槽与 SIMD 操作数的使用归集；不新增运行期状态。

use super::super::{Aliases, CompileError, Compiler, Slot};
use crate::{frontend::DecodeError, ir::*, source::Isa};
use yaxpeax_arch::{Decoder, U8Reader};
use yaxpeax_arm::armv8::a64::{InstDecoder, Operand};

impl Aliases {
    pub(in crate::backend) fn vector_usage(operation: VectorOp) -> Result<u32, CompileError> {
        let (mut gpr, mut vectors, mut slots) = (0, 0, Vec::new());
        Self::use_vector_operation(operation, &mut gpr, &mut vectors, &mut slots)?;
        Ok(vectors)
    }

    pub(super) fn use_vector_operation(
        operation: VectorOp,
        gpr: &mut u32,
        vectors: &mut u32,
        slots: &mut Vec<Slot>,
    ) -> Result<(), CompileError> {
        match operation {
            VectorOp::Shift {
                destination,
                left,
                count,
                ..
            } => {
                *vectors |=
                    Self::vector_mask(destination.into(), 1)? | Self::vector_mask(left.into(), 1)?;
                match count {
                    VectorCount::Immediate(_) => {}
                    VectorCount::Source(source) | VectorCount::Lanes(source) => match source {
                        VectorSource::Register(index) => {
                            *vectors |= Self::vector_mask(index.into(), 1)?
                        }
                        VectorSource::Memory { address, .. } => {
                            Self::use_address(address, gpr, slots)?
                        }
                    },
                }
            }
            VectorOp::Move {
                destination,
                source,
                ..
            } => {
                *vectors |=
                    Self::vector_mask(destination.into(), 1)? | Self::vector_mask(source.into(), 1)?
            }
            VectorOp::Permute32 {
                destination,
                indices,
                source,
            }
            | VectorOp::PermuteWithin {
                destination,
                indices,
                source,
                ..
            } => {
                *vectors |= Self::vector_mask(destination.into(), 1)?
                    | Self::vector_mask(indices.into(), 1)?;
                match source {
                    VectorSource::Register(register) => {
                        *vectors |= Self::vector_mask(register.into(), 1)?
                    }
                    VectorSource::Memory { address, .. } => Self::use_address(address, gpr, slots)?,
                }
            }
            VectorOp::PackedConvert {
                destination,
                source,
                ..
            }
            | VectorOp::Broadcast {
                destination,
                source,
                ..
            }
            | VectorOp::Duplicate {
                destination,
                source,
                ..
            }
            | VectorOp::Permute64 {
                destination,
                source,
                ..
            } => {
                *vectors |= Self::vector_mask(destination.into(), 1)?;
                match source {
                    VectorSource::Register(register) => {
                        *vectors |= Self::vector_mask(register.into(), 1)?
                    }
                    VectorSource::Memory { address, .. } => Self::use_address(address, gpr, slots)?,
                }
            }
            VectorOp::Permute128 {
                destination,
                left,
                right,
                ..
            }
            | VectorOp::Insert128 {
                destination,
                left,
                right,
                ..
            } => {
                *vectors |=
                    Self::vector_mask(destination.into(), 1)? | Self::vector_mask(left.into(), 1)?;
                match right {
                    VectorSource::Register(register) => {
                        *vectors |= Self::vector_mask(register.into(), 1)?
                    }
                    VectorSource::Memory { address, .. } => Self::use_address(address, gpr, slots)?,
                }
            }
            VectorOp::Extract128 {
                destination,
                source,
                ..
            } => {
                match destination {
                    VectorDestination::Register(register) => {
                        *vectors |= Self::vector_mask(register.into(), 1)?
                    }
                    VectorDestination::Memory(address) => Self::use_address(address, gpr, slots)?,
                }
                *vectors |= Self::vector_mask(source.into(), 1)?;
            }
            VectorOp::ScalarInsert {
                destination,
                left,
                source,
                ..
            } => {
                *vectors |= Self::vector_mask(destination.into(), 1)?
                    | Self::vector_mask(left.into(), 1)?
                    | Self::vector_mask(source.into(), 1)?;
            }
            VectorOp::Convert {
                destination,
                left,
                source,
                ..
            } => {
                *vectors |=
                    Self::vector_mask(destination.into(), 1)? | Self::vector_mask(left.into(), 1)?;
                match source {
                    VectorSource::Register(register) => {
                        *vectors |= Self::vector_mask(register.into(), 1)?
                    }
                    VectorSource::Memory { address, .. } => Self::use_address(address, gpr, slots)?,
                }
            }
            VectorOp::ToPackedInteger {
                destination,
                source,
                ..
            } => {
                *vectors |= Self::vector_mask(destination.into(), 1)?;
                match source {
                    VectorSource::Register(register) => {
                        *vectors |= Self::vector_mask(register.into(), 1)?
                    }
                    VectorSource::Memory { address, .. } => Self::use_address(address, gpr, slots)?,
                }
            }
            VectorOp::ToInteger {
                destination,
                source,
                ..
            } => {
                Self::use_register(destination, gpr, slots)?;
                match source {
                    VectorSource::Register(register) => {
                        *vectors |= Self::vector_mask(register.into(), 1)?
                    }
                    VectorSource::Memory { address, .. } => Self::use_address(address, gpr, slots)?,
                }
            }
            VectorOp::FromGeneral {
                destination,
                source,
                ..
            } => {
                Self::use_register(source, gpr, slots)?;
                *vectors |= Self::vector_mask(destination.into(), 1)?;
            }
            VectorOp::InsertGeneral {
                destination,
                left,
                source,
                ..
            }
            | VectorOp::FromInteger {
                destination,
                left,
                source,
                ..
            } => {
                *vectors |=
                    Self::vector_mask(destination.into(), 1)? | Self::vector_mask(left.into(), 1)?;
                match source {
                    crate::ir::Operand::Value(value) => Self::use_value(value, gpr, slots)?,
                    crate::ir::Operand::Memory(address) => Self::use_address(address, gpr, slots)?,
                }
            }
            VectorOp::ExtractGeneral {
                destination,
                source,
                ..
            } => {
                match destination {
                    crate::ir::Operand::Value(value) => Self::use_value(value, gpr, slots)?,
                    crate::ir::Operand::Memory(address) => Self::use_address(address, gpr, slots)?,
                }
                *vectors |= Self::vector_mask(source.into(), 1)?;
            }
            VectorOp::ToGeneral {
                destination,
                source,
                ..
            }
            | VectorOp::Mask {
                destination,
                source,
                ..
            } => {
                Self::use_register(destination, gpr, slots)?;
                *vectors |= Self::vector_mask(source.into(), 1)?;
            }
            VectorOp::Compare { left, right, .. }
            | VectorOp::Predicate { left, right, .. }
            | VectorOp::MinMax { left, right, .. } => {
                *vectors |= Self::vector_mask(left.into(), 1)?;
                match right {
                    VectorSource::Register(register) => {
                        *vectors |= Self::vector_mask(register.into(), 1)?
                    }
                    VectorSource::Memory { address, .. } => Self::use_address(address, gpr, slots)?,
                }
            }
            VectorOp::Shuffle {
                destination,
                left,
                source,
                ..
            } => {
                *vectors |=
                    Self::vector_mask(destination.into(), 1)? | Self::vector_mask(left.into(), 1)?;
                match source {
                    VectorSource::Register(source) => {
                        *vectors |= Self::vector_mask(source.into(), 1)?
                    }
                    VectorSource::Memory { address, .. } => Self::use_address(address, gpr, slots)?,
                }
            }
            VectorOp::MaskMemory {
                register,
                mask,
                address,
                ..
            } => {
                *vectors |=
                    Self::vector_mask(register.into(), 1)? | Self::vector_mask(mask.into(), 1)?;
                Self::use_address(address, gpr, slots)?;
            }
            VectorOp::PartialMemory {
                register,
                left,
                address,
                ..
            } => {
                *vectors |=
                    Self::vector_mask(register.into(), 1)? | Self::vector_mask(left.into(), 1)?;
                Self::use_address(address, gpr, slots)?;
            }
            VectorOp::InsertLane {
                destination,
                left,
                source,
                ..
            } => {
                *vectors |= Self::vector_mask(destination.into(), 1)?
                    | Self::vector_mask(left.into(), 1)?
                    | Self::vector_mask(source.into(), 1)?;
            }
            VectorOp::FpBinary {
                destination,
                left,
                right,
                ..
            }
            | VectorOp::DotProduct {
                destination,
                left,
                right,
                ..
            } => {
                *vectors |=
                    Self::vector_mask(destination.into(), 1)? | Self::vector_mask(left.into(), 1)?;
                match right {
                    VectorSource::Register(register) => {
                        *vectors |= Self::vector_mask(register.into(), 1)?
                    }
                    VectorSource::Memory { address, .. } => Self::use_address(address, gpr, slots)?,
                }
            }
            VectorOp::Select {
                destination,
                left,
                right,
                mask,
                ..
            } => {
                *vectors |= Self::vector_mask(destination.into(), 1)?
                    | Self::vector_mask(left.into(), 1)?
                    | Self::vector_mask(mask.into(), 1)?;
                match right {
                    VectorSource::Register(register) => {
                        *vectors |= Self::vector_mask(register.into(), 1)?
                    }
                    VectorSource::Memory { address, .. } => Self::use_address(address, gpr, slots)?,
                }
            }
            VectorOp::Widen {
                destination,
                source,
                ..
            } => {
                *vectors |= Self::vector_mask(destination.into(), 1)?;
                match source {
                    VectorSource::Register(register) => {
                        *vectors |= Self::vector_mask(register.into(), 1)?
                    }
                    VectorSource::Memory { address, .. } => Self::use_address(address, gpr, slots)?,
                }
            }
            VectorOp::Test { left, right } => {
                *vectors |= Self::vector_mask(left.into(), 1)?;
                match right {
                    VectorSource::Register(register) => {
                        *vectors |= Self::vector_mask(register.into(), 1)?
                    }
                    VectorSource::Memory { address, .. } => Self::use_address(address, gpr, slots)?,
                }
            }
            VectorOp::Unary {
                destination,
                source,
                ..
            }
            | VectorOp::CryptoUnary {
                destination,
                source,
                ..
            } => {
                *vectors |= Self::vector_mask(destination.into(), 1)?;
                match source {
                    VectorSource::Register(register) => {
                        *vectors |= Self::vector_mask(register.into(), 1)?
                    }
                    VectorSource::Memory { address, .. } => Self::use_address(address, gpr, slots)?,
                }
            }
            VectorOp::FpUnary {
                destination,
                left,
                source,
                ..
            }
            | VectorOp::Round {
                destination,
                left,
                source,
                ..
            } => {
                *vectors |=
                    Self::vector_mask(destination.into(), 1)? | Self::vector_mask(left.into(), 1)?;
                match source {
                    VectorSource::Register(register) => {
                        *vectors |= Self::vector_mask(register.into(), 1)?
                    }
                    VectorSource::Memory { address, .. } => Self::use_address(address, gpr, slots)?,
                }
            }
            VectorOp::Hash {
                destination,
                left,
                right,
                third,
                ..
            } => {
                *vectors |=
                    Self::vector_mask(destination.into(), 1)? | Self::vector_mask(left.into(), 1)?;
                match right {
                    VectorSource::Register(register) => {
                        *vectors |= Self::vector_mask(register.into(), 1)?
                    }
                    VectorSource::Memory { address, .. } => Self::use_address(address, gpr, slots)?,
                }
                if let Some(third) = third {
                    *vectors |= Self::vector_mask(third.into(), 1)?;
                }
            }
            VectorOp::Binary {
                destination,
                left,
                right,
                ..
            }
            | VectorOp::CryptoBinary {
                destination,
                left,
                right,
                ..
            } => {
                *vectors |=
                    Self::vector_mask(destination.into(), 1)? | Self::vector_mask(left.into(), 1)?;
                match right {
                    VectorSource::Register(register) => {
                        *vectors |= Self::vector_mask(register.into(), 1)?
                    }
                    VectorSource::Memory { address, .. } => Self::use_address(address, gpr, slots)?,
                }
            }
        }
        Ok(())
    }

    pub(super) fn use_register(
        register: Register,
        gpr: &mut u32,
        slots: &mut Vec<Slot>,
    ) -> Result<(), CompileError> {
        match register {
            Register::HighByte(index) if index < 4 => {
                *gpr |= 1 << index;
                return Ok(());
            }
            Register::Gpr(index) if index < 31 => {
                *gpr |= 1 << index;
                if !Compiler::reserved(index) {
                    return Ok(());
                }
            }
            // A64 SP stays in the hardware SP for the whole native call.
            Register::Sp | Register::Zero => return Ok(()),
            _ => return Err(CompileError::Register),
        }
        let slot = Slot::Register(register);
        if !slots.contains(&slot) {
            slots.push(slot);
        }
        Ok(())
    }

    pub(super) fn use_value(
        value: Value,
        gpr: &mut u32,
        slots: &mut Vec<Slot>,
    ) -> Result<(), CompileError> {
        if let Value::Register(register) = value {
            Self::use_register(register, gpr, slots)?;
        }
        Ok(())
    }

    pub(super) fn use_tls(tls: Tls, slots: &mut Vec<Slot>) {
        let slot = Slot::Tls(tls);
        if !slots.contains(&slot) {
            slots.push(slot);
        }
    }

    pub(super) fn use_address(
        address: Address,
        gpr: &mut u32,
        slots: &mut Vec<Slot>,
    ) -> Result<(), CompileError> {
        Self::use_value(address.base, gpr, slots)?;
        if let Some(index) = address.index {
            Self::use_register(index.register, gpr, slots)?;
        }
        if let Some(segment) = address.segment {
            Self::use_tls(segment, slots);
        }
        Ok(())
    }

    pub(super) fn use_memory(
        address: MemoryAddress,
        gpr: &mut u32,
        slots: &mut Vec<Slot>,
    ) -> Result<(), CompileError> {
        match address {
            MemoryAddress::Offset(address) => Self::use_address(address, gpr, slots),
            MemoryAddress::Indexed { base, .. } => Self::use_register(base, gpr, slots),
        }
    }

    pub(super) fn vector_mask(first: u16, count: u8) -> Result<u32, CompileError> {
        if first >= 32 {
            return Err(CompileError::Register);
        }
        Ok((0..count).fold(0, |mask, offset| {
            mask | (1 << ((first + u16::from(offset)) & 31))
        }))
    }

    pub(super) fn instruction_vectors(word: u32, pc: u64) -> Result<u32, CompileError> {
        // 其他编码组没有 Q 操作数，包括显式实现的系统寄存器指令。
        if !matches!((word >> 25) & 15, 7 | 15) {
            return Ok(0);
        }
        let bytes = word.to_le_bytes();
        let instruction = InstDecoder::default()
            .decode(&mut U8Reader::new(&bytes))
            .map_err(|_| DecodeError::Invalid { isa: Isa::A64, pc })?;
        let mut used = 0;
        for operand in instruction.operands {
            let (first, count) = match operand {
                Operand::SIMDRegister(_, index)
                | Operand::SIMDRegisterElements(_, index, _)
                | Operand::SIMDRegisterElementsLane(_, index, _, _)
                | Operand::SIMDRegisterElementsMultipleLane(_, index, _, _, _) => (index, 1),
                Operand::SIMDRegisterGroup(_, first, _, count)
                | Operand::SIMDRegisterGroupLane(first, _, count, _) => (first, count),
                _ => continue,
            };
            used |= Self::vector_mask(first, count)?;
        }
        Ok(used)
    }
}
