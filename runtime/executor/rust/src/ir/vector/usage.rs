//! `VectorOp` 涉及的全部向量寄存器位掩码（含目的与源）。
use super::{VectorCount, VectorDestination, VectorOp, VectorSource};

const fn vector_bit(register: u8) -> Option<u32> {
    if register >= 32 {
        None
    } else {
        Some(1_u32 << register)
    }
}

const fn source_mask(source: VectorSource) -> Option<u32> {
    match source {
        VectorSource::Register(register) => vector_bit(register),
        VectorSource::Memory { .. } => Some(0),
    }
}

impl VectorOp {
    /// 返回本操作读写的全部向量寄存器掩码；若任一编号超出 32 个向量槽则返回 `None`。
    pub fn used_registers(self) -> Option<u32> {
        match self {
            Self::FromGeneral {
                destination: register,
                ..
            }
            | Self::ExtractGeneral {
                source: register, ..
            }
            | Self::ToGeneral {
                source: register, ..
            }
            | Self::Mask {
                source: register, ..
            } => vector_bit(register),
            Self::ToInteger { source, .. } => source_mask(source),
            Self::Move {
                destination: a,
                source: b,
                ..
            }
            | Self::InsertGeneral {
                destination: a,
                left: b,
                ..
            }
            | Self::FromInteger {
                destination: a,
                left: b,
                ..
            }
            | Self::MaskMemory {
                register: a,
                mask: b,
                ..
            }
            | Self::PartialMemory {
                register: a,
                left: b,
                ..
            } => Some(vector_bit(a)? | vector_bit(b)?),
            Self::ScalarInsert {
                destination,
                left,
                source,
                ..
            }
            | Self::InsertLane {
                destination,
                left,
                source,
                ..
            } => Some(vector_bit(destination)? | vector_bit(left)? | vector_bit(source)?),
            Self::PackedConvert {
                destination: a,
                source,
                ..
            }
            | Self::Broadcast {
                destination: a,
                source,
                ..
            }
            | Self::Duplicate {
                destination: a,
                source,
                ..
            }
            | Self::Permute64 {
                destination: a,
                source,
                ..
            }
            | Self::ToPackedInteger {
                destination: a,
                source,
                ..
            }
            | Self::Widen {
                destination: a,
                source,
                ..
            }
            | Self::Unary {
                destination: a,
                source,
                ..
            }
            | Self::CryptoUnary {
                destination: a,
                source,
                ..
            }
            | Self::Compare {
                left: a,
                right: source,
                ..
            }
            | Self::Test {
                left: a,
                right: source,
                ..
            } => Some(vector_bit(a)? | source_mask(source)?),
            Self::Permute32 {
                destination: a,
                indices: b,
                source,
            }
            | Self::PermuteWithin {
                destination: a,
                source: b,
                indices: source,
                ..
            }
            | Self::Permute128 {
                destination: a,
                left: b,
                right: source,
                ..
            }
            | Self::Insert128 {
                destination: a,
                left: b,
                right: source,
                ..
            }
            | Self::Predicate {
                destination: a,
                left: b,
                right: source,
                ..
            }
            | Self::MinMax {
                destination: a,
                left: b,
                right: source,
                ..
            }
            | Self::FpBinary {
                destination: a,
                left: b,
                right: source,
                ..
            }
            | Self::DotProduct {
                destination: a,
                left: b,
                right: source,
                ..
            }
            | Self::InsertFloat {
                destination: a,
                left: b,
                source,
                ..
            }
            | Self::Fma {
                destination: a,
                second: b,
                third: source,
                ..
            }
            | Self::Binary {
                destination: a,
                left: b,
                right: source,
                ..
            }
            | Self::CryptoBinary {
                destination: a,
                left: b,
                right: source,
                ..
            }
            | Self::Convert {
                destination: a,
                left: b,
                source,
                ..
            }
            | Self::Shuffle {
                destination: a,
                left: b,
                source,
                ..
            }
            | Self::FpUnary {
                destination: a,
                left: b,
                source,
                ..
            }
            | Self::Round {
                destination: a,
                left: b,
                source,
                ..
            } => Some(vector_bit(a)? | vector_bit(b)? | source_mask(source)?),
            Self::Select {
                destination,
                left,
                right,
                mask,
                ..
            } => Some(
                vector_bit(destination)?
                    | vector_bit(left)?
                    | vector_bit(mask)?
                    | source_mask(right)?,
            ),
            Self::Shift {
                destination,
                left,
                count,
                ..
            } => {
                let mut mask = vector_bit(destination)? | vector_bit(left)?;
                if let VectorCount::Source(source) | VectorCount::Lanes(source) = count {
                    mask |= source_mask(source)?;
                }
                Some(mask)
            }
            Self::Extract128 {
                destination,
                source,
                ..
            } => {
                let dst = match destination {
                    VectorDestination::Register(register) => vector_bit(register)?,
                    VectorDestination::Memory(_) => 0,
                };
                Some(dst | vector_bit(source)?)
            }
            Self::Hash {
                destination,
                left,
                right,
                third,
                ..
            } => {
                let mut mask = vector_bit(destination)? | vector_bit(left)? | source_mask(right)?;
                if let Some(third) = third {
                    mask |= vector_bit(third)?;
                }
                Some(mask)
            }
        }
    }
}
