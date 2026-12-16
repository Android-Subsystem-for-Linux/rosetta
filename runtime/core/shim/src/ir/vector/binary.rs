//! 128 位向量二元/一元整数与位运算及其冷恢复软件求值。
use super::VectorMultiply;
use crate::ir::Width;

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorBinary {
    And,
    AndNot,
    Or,
    Xor,
    Add(Width),
    Sub(Width),
    Equal(Width),
    GreaterSigned(Width),
    Interleave {
        width: Width,
        high: bool,
    },
    ShuffleBytes,
    Horizontal {
        width: Width,
        subtract: bool,
        saturating: bool,
    },
    Sign(Width),
    Align(u8),
    BlendImmediate {
        width: Width,
        control: u8,
    },
    LaneMinMax {
        width: Width,
        signed: bool,
        maximum: bool,
    },
    Pack {
        to: Width,
        unsigned: bool,
    },
    Saturating {
        width: Width,
        signed: bool,
        subtract: bool,
    },
    RoundedAverage(Width),
    SumAbsoluteDifference,
    Multiply(VectorMultiply),
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorUnary {
    Abs(Width),
}

impl VectorBinary {
    pub fn evaluate(self, left: [u8; 16], right: [u8; 16]) -> [u8; 16] {
        let width = match self {
            Self::Multiply(kind) => return kind.evaluate(left, right),
            Self::Interleave { width, high } => return Self::interleave(left, right, width, high),
            Self::ShuffleBytes => {
                return core::array::from_fn(|index| {
                    let source = right[index];
                    if source & 0x80 == 0 {
                        left[usize::from(source & 0x0f)]
                    } else {
                        0
                    }
                });
            }
            Self::Horizontal {
                width,
                subtract,
                saturating,
            } => return Self::horizontal(left, right, width, subtract, saturating),
            Self::Sign(width) => return Self::sign(left, right, width),
            Self::Align(control) => {
                return core::array::from_fn(|index| {
                    let source = usize::from(control) + index;
                    if source >= 32 {
                        0
                    } else if source < 16 {
                        right[source]
                    } else {
                        left[source - 16]
                    }
                });
            }
            Self::BlendImmediate { width, control } => {
                let bytes = usize::from(width.bits() / 8);
                return core::array::from_fn(|index| {
                    if control & (1 << (index / bytes)) == 0 {
                        left[index]
                    } else {
                        right[index]
                    }
                });
            }
            Self::Pack { to, unsigned } => return Self::pack(left, right, to, unsigned),
            Self::Saturating {
                width,
                signed,
                subtract,
            } => return Self::saturating(left, right, width, signed, subtract),
            Self::RoundedAverage(width) => {
                let bytes = usize::from(width.bits() / 8);
                return core::array::from_fn(|index| {
                    let start = (index / bytes) * bytes;
                    let value =
                        (Self::lane(&left, start, width) + Self::lane(&right, start, width) + 1)
                            >> 1;
                    value.to_le_bytes()[index % bytes]
                });
            }
            Self::SumAbsoluteDifference => {
                let mut result = [0; 16];
                for (offset, start) in [(0, 0), (8, 8)] {
                    let value = (start..start + 8).fold(0_u64, |sum, index| {
                        sum + u64::from(left[index].abs_diff(right[index]))
                    });
                    result[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
                }
                return result;
            }
            Self::Add(width)
            | Self::Sub(width)
            | Self::Equal(width)
            | Self::GreaterSigned(width)
            | Self::LaneMinMax { width, .. } => width,
            _ => {
                return core::array::from_fn(|i| match self {
                    Self::And => left[i] & right[i],
                    Self::AndNot => !left[i] & right[i],
                    Self::Or => left[i] | right[i],
                    Self::Xor => left[i] ^ right[i],
                    _ => unreachable!("integer lanes handled separately"),
                });
            }
        };
        let bytes = usize::from(width.bits() / 8);
        let mut result = [0; 16];
        for start in (0..16).step_by(bytes) {
            let mut a = [0; 8];
            let mut b = [0; 8];
            a[..bytes].copy_from_slice(&left[start..start + bytes]);
            b[..bytes].copy_from_slice(&right[start..start + bytes]);
            let (a, b) = (u64::from_le_bytes(a), u64::from_le_bytes(b));
            let value = match self {
                Self::Add(_) => a.wrapping_add(b),
                Self::Sub(_) => a.wrapping_sub(b),
                Self::Equal(_) => {
                    if a == b {
                        u64::MAX
                    } else {
                        0
                    }
                }
                Self::GreaterSigned(_) => {
                    let shift = 64 - width.bits();
                    if ((a << shift) as i64) > ((b << shift) as i64) {
                        u64::MAX
                    } else {
                        0
                    }
                }
                Self::LaneMinMax {
                    signed, maximum, ..
                } => {
                    let shift = 64 - width.bits();
                    let less = if signed {
                        ((a << shift) as i64) < ((b << shift) as i64)
                    } else {
                        a < b
                    };
                    if less == maximum { b } else { a }
                }
                _ => unreachable!("lane arithmetic and comparison"),
            };
            result[start..start + bytes].copy_from_slice(&value.to_le_bytes()[..bytes]);
        }
        result
    }

    fn pack(left: [u8; 16], right: [u8; 16], to: Width, unsigned: bool) -> [u8; 16] {
        let target_bytes = usize::from(to.bits() / 8);
        let from = match to {
            Width::Byte => Width::Half,
            Width::Half => Width::Word,
            _ => unreachable!("packed narrowing width"),
        };
        let input_lanes = 8 / target_bytes;
        let mut result = [0; 16];
        for (half, source) in [(0, &left), (1, &right)] {
            for lane in 0..input_lanes {
                let start = lane * target_bytes * 2;
                let value = i128::from(Self::signed_lane(source, start, from));
                let value = if unsigned {
                    value.clamp(0, (1_i128 << to.bits()) - 1)
                } else {
                    value.clamp(
                        -(1_i128 << (to.bits() - 1)),
                        (1_i128 << (to.bits() - 1)) - 1,
                    )
                };
                let destination = (half * input_lanes + lane) * target_bytes;
                result[destination..destination + target_bytes]
                    .copy_from_slice(&value.to_le_bytes()[..target_bytes]);
            }
        }
        result
    }

    fn saturating(
        left: [u8; 16],
        right: [u8; 16],
        width: Width,
        signed: bool,
        subtract: bool,
    ) -> [u8; 16] {
        let bytes = usize::from(width.bits() / 8);
        let mut result = [0; 16];
        for start in (0..16).step_by(bytes) {
            let (a, b) = if signed {
                (
                    i128::from(Self::signed_lane(&left, start, width)),
                    i128::from(Self::signed_lane(&right, start, width)),
                )
            } else {
                (
                    i128::from(Self::lane(&left, start, width)),
                    i128::from(Self::lane(&right, start, width)),
                )
            };
            let value = if subtract { a - b } else { a + b };
            let value = if signed {
                value.clamp(
                    -(1_i128 << (width.bits() - 1)),
                    (1_i128 << (width.bits() - 1)) - 1,
                )
            } else {
                value.clamp(0, (1_i128 << width.bits()) - 1)
            };
            result[start..start + bytes].copy_from_slice(&value.to_le_bytes()[..bytes]);
        }
        result
    }

    fn horizontal(
        left: [u8; 16],
        right: [u8; 16],
        width: Width,
        subtract: bool,
        saturating: bool,
    ) -> [u8; 16] {
        let bytes = usize::from(width.bits() / 8);
        let lanes = 16 / bytes;
        let mut result = [0; 16];
        for lane in 0..lanes {
            let (source, pair) = if lane < lanes / 2 {
                (&left, lane)
            } else {
                (&right, lane - lanes / 2)
            };
            let start = pair * bytes * 2;
            let (a, b) = (
                Self::lane(source, start, width),
                Self::lane(source, start + bytes, width),
            );
            let value = if saturating {
                let (a, b) = (
                    i128::from(Self::signed_lane(source, start, width)),
                    i128::from(Self::signed_lane(source, start + bytes, width)),
                );
                let value = if subtract { a - b } else { a + b };
                let shift = width.bits() - 1;
                value.clamp(-(1_i128 << shift), (1_i128 << shift) - 1) as u64
            } else if subtract {
                a.wrapping_sub(b)
            } else {
                a.wrapping_add(b)
            };
            result[lane * bytes..(lane + 1) * bytes].copy_from_slice(&value.to_le_bytes()[..bytes]);
        }
        result
    }

    fn sign(left: [u8; 16], right: [u8; 16], width: Width) -> [u8; 16] {
        let bytes = usize::from(width.bits() / 8);
        let mut result = [0; 16];
        for start in (0..16).step_by(bytes) {
            let control = Self::signed_lane(&right, start, width);
            let value = if control < 0 {
                0_u64.wrapping_sub(Self::lane(&left, start, width))
            } else if control == 0 {
                0
            } else {
                Self::lane(&left, start, width)
            };
            result[start..start + bytes].copy_from_slice(&value.to_le_bytes()[..bytes]);
        }
        result
    }

    fn lane(value: &[u8; 16], start: usize, width: Width) -> u64 {
        let bytes = usize::from(width.bits() / 8);
        let mut lane = [0; 8];
        lane[..bytes].copy_from_slice(&value[start..start + bytes]);
        u64::from_le_bytes(lane)
    }

    fn signed_lane(value: &[u8; 16], start: usize, width: Width) -> i64 {
        let shift = 64 - width.bits();
        ((Self::lane(value, start, width) << shift) as i64) >> shift
    }

    fn interleave(left: [u8; 16], right: [u8; 16], width: Width, high: bool) -> [u8; 16] {
        let bytes = usize::from(width.bits() / 8);
        let first = if high { 8 } else { 0 };
        let mut result = [0; 16];
        for lane in 0..8 / bytes {
            let source = first + lane * bytes;
            let destination = lane * bytes * 2;
            result[destination..destination + bytes].copy_from_slice(&left[source..source + bytes]);
            result[destination + bytes..destination + bytes * 2]
                .copy_from_slice(&right[source..source + bytes]);
        }
        result
    }
}

impl VectorUnary {
    pub fn evaluate(self, source: [u8; 16]) -> [u8; 16] {
        let Self::Abs(width) = self;
        let bytes = usize::from(width.bits() / 8);
        let mut result = [0; 16];
        for start in (0..16).step_by(bytes) {
            let value = if VectorBinary::signed_lane(&source, start, width) < 0 {
                0_u64.wrapping_sub(VectorBinary::lane(&source, start, width))
            } else {
                VectorBinary::lane(&source, start, width)
            };
            result[start..start + bytes].copy_from_slice(&value.to_le_bytes()[..bytes]);
        }
        result
    }
}
