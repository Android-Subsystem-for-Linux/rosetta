//! 模型按无符号整数模运算和逐位真值定义，不调用生产VectorBinary。
use super::encoding;

#[derive(Clone, Copy, Debug)]
pub(super) enum Kind {
    And,
    AndNot,
    Or,
    Xor,
    Add(u8),
    Sub(u8),
    Equal(u8),
    Greater(u8),
    Interleave {
        bits: u8,
        high: bool,
    },
    ShuffleBytes,
    Horizontal {
        bits: u8,
        subtract: bool,
        saturating: bool,
    },
    Sign(u8),
    Abs(u8),
    Align(u8),
    BlendImmediate(u8),
    LaneMinMax {
        bits: u8,
        signed: bool,
        maximum: bool,
    },
    Pack {
        bits: u8,
        unsigned: bool,
    },
    Saturating {
        bits: u8,
        signed: bool,
        subtract: bool,
    },
    RoundedAverage(u8),
    SumAbsoluteDifference,
    Multiply(super::multiply::Product),
}

impl Kind {
    pub fn apply(self, left: [u8; 16], right: [u8; 16]) -> [u8; 16] {
        if let Self::Multiply(kind) = self {
            return kind.apply(left, right);
        }
        if let Self::Horizontal {
            bits,
            subtract,
            saturating,
        } = self
        {
            return Self::horizontal(left, right, bits, subtract, saturating);
        }
        if let Self::Sign(bits) = self {
            return Self::sign(left, right, bits);
        }
        if let Self::Abs(bits) = self {
            return Self::abs(right, bits);
        }
        if let Self::Align(control) = self {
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
        if let Self::BlendImmediate(control) = self {
            return core::array::from_fn(|index| {
                if control & (1 << (index / 2)) == 0 {
                    left[index]
                } else {
                    right[index]
                }
            });
        }
        if let Self::LaneMinMax {
            bits,
            signed,
            maximum,
        } = self
        {
            return Self::lane_minmax(left, right, bits, signed, maximum);
        }
        if let Self::Pack { bits, unsigned } = self {
            return Self::pack(left, right, bits, unsigned);
        }
        if let Self::Saturating {
            bits,
            signed,
            subtract,
        } = self
        {
            return Self::saturating(left, right, bits, signed, subtract);
        }
        if let Self::RoundedAverage(bits) = self {
            let length = usize::from(bits / 8);
            let mut result = [0; 16];
            for lane in 0..16 / length {
                let value = (Self::read_unsigned(&left, lane, length)
                    + Self::read_unsigned(&right, lane, length)
                    + 1)
                    >> 1;
                for byte in 0..length {
                    result[lane * length + byte] = (value >> (byte * 8)) as u8;
                }
            }
            return result;
        }
        if let Self::SumAbsoluteDifference = self {
            let mut result = [0; 16];
            for (offset, start) in [(0, 0), (8, 8)] {
                let value = (start..start + 8).fold(0_u64, |sum, index| {
                    sum + u64::from(left[index].abs_diff(right[index]))
                });
                result[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
            }
            return result;
        }
        if let Self::ShuffleBytes = self {
            return core::array::from_fn(|index| {
                let source = right[index];
                if source & 0x80 == 0 {
                    left[usize::from(source & 0x0f)]
                } else {
                    0
                }
            });
        }
        if let Self::Interleave { bits, high } = self {
            let start = if high { 8 } else { 0 };
            let bytes = usize::from(bits / 8);
            return left[start..start + 8]
                .chunks_exact(bytes)
                .zip(right[start..start + 8].chunks_exact(bytes))
                .flat_map(|(a, b)| a.iter().chain(b))
                .copied()
                .collect::<Vec<_>>()
                .try_into()
                .unwrap();
        }
        let bits = match self {
            Self::Add(bits) | Self::Sub(bits) | Self::Equal(bits) | Self::Greater(bits) => bits,
            _ => 8,
        };
        let length = usize::from(bits / 8);
        let modulus = 1i128 << bits;
        let mut result = [0; 16];
        for lane in 0..16 / length {
            let read = |v: [u8; 16]| {
                (0..length).fold(0i128, |n, byte| {
                    n + (i128::from(v[lane * length + byte]) << (byte * 8))
                })
            };
            let (a, b) = (read(left), read(right));
            let value = match self {
                Self::And => a & b,
                Self::AndNot => (modulus - 1 - a) & b,
                Self::Or => a | b,
                Self::Xor => a ^ b,
                Self::Add(_) => (a + b).rem_euclid(modulus),
                Self::Sub(_) => (a - b).rem_euclid(modulus),
                Self::Equal(_) => {
                    if a == b {
                        modulus - 1
                    } else {
                        0
                    }
                }
                Self::Greater(_) => {
                    let signed = |v| if v >= modulus / 2 { v - modulus } else { v };
                    if signed(a) > signed(b) {
                        modulus - 1
                    } else {
                        0
                    }
                }
                Self::Interleave { .. } => unreachable!("handled before lane arithmetic"),
                Self::ShuffleBytes => unreachable!("handled before lane arithmetic"),
                Self::Horizontal { .. }
                | Self::Sign(_)
                | Self::Abs(_)
                | Self::Align(_)
                | Self::BlendImmediate(_)
                | Self::LaneMinMax { .. }
                | Self::Pack { .. }
                | Self::Saturating { .. }
                | Self::RoundedAverage(_)
                | Self::SumAbsoluteDifference => {
                    unreachable!("handled before lane arithmetic")
                }
                Self::Multiply(_) => unreachable!("handled before lane arithmetic"),
            };
            for byte in 0..length {
                result[lane * length + byte] = (value >> (byte * 8)) as u8;
            }
        }
        result
    }

    fn horizontal(
        left: [u8; 16],
        right: [u8; 16],
        bits: u8,
        subtract: bool,
        saturating: bool,
    ) -> [u8; 16] {
        let length = usize::from(bits / 8);
        let lanes = 16 / length;
        let mut result = [0; 16];
        for lane in 0..lanes {
            let (source, pair) = if lane < lanes / 2 {
                (&left, lane)
            } else {
                (&right, lane - lanes / 2)
            };
            let a = Self::read_signed(source, pair * 2, length);
            let b = Self::read_signed(source, pair * 2 + 1, length);
            let value = if subtract { a - b } else { a + b };
            let value = if saturating {
                value.clamp(-(1_i128 << (bits - 1)), (1_i128 << (bits - 1)) - 1)
            } else {
                value.rem_euclid(1_i128 << bits)
            };
            for byte in 0..length {
                result[lane * length + byte] = (value >> (byte * 8)) as u8;
            }
        }
        result
    }

    fn sign(left: [u8; 16], right: [u8; 16], bits: u8) -> [u8; 16] {
        let length = usize::from(bits / 8);
        let modulus = 1_i128 << bits;
        let mut result = [0; 16];
        for lane in 0..16 / length {
            let value = Self::read_signed(&left, lane, length);
            let control = Self::read_signed(&right, lane, length);
            let value = if control < 0 {
                -value
            } else if control == 0 {
                0
            } else {
                value
            };
            let value = value.rem_euclid(modulus);
            for byte in 0..length {
                result[lane * length + byte] = (value >> (byte * 8)) as u8;
            }
        }
        result
    }

    fn abs(source: [u8; 16], bits: u8) -> [u8; 16] {
        let length = usize::from(bits / 8);
        let modulus = 1_i128 << bits;
        let mut result = [0; 16];
        for lane in 0..16 / length {
            let value = Self::read_signed(&source, lane, length);
            let value = if value < 0 { -value } else { value }.rem_euclid(modulus);
            for byte in 0..length {
                result[lane * length + byte] = (value >> (byte * 8)) as u8;
            }
        }
        result
    }

    fn pack(left: [u8; 16], right: [u8; 16], bits: u8, unsigned: bool) -> [u8; 16] {
        let length = usize::from(bits / 8);
        let input_lanes = 8 / length;
        let mut result = [0; 16];
        for (half, source) in [(0, &left), (1, &right)] {
            for lane in 0..input_lanes {
                let value = Self::read_signed(source, lane, length * 2);
                let value = if unsigned {
                    value.clamp(0, (1_i128 << bits) - 1)
                } else {
                    value.clamp(-(1_i128 << (bits - 1)), (1_i128 << (bits - 1)) - 1)
                };
                let destination = (half * input_lanes + lane) * length;
                result[destination..destination + length]
                    .copy_from_slice(&value.to_le_bytes()[..length]);
            }
        }
        result
    }

    fn saturating(
        left: [u8; 16],
        right: [u8; 16],
        bits: u8,
        signed: bool,
        subtract: bool,
    ) -> [u8; 16] {
        let length = usize::from(bits / 8);
        let mut result = [0; 16];
        for lane in 0..16 / length {
            let (a, b) = if signed {
                (
                    Self::read_signed(&left, lane, length),
                    Self::read_signed(&right, lane, length),
                )
            } else {
                (
                    Self::read_unsigned(&left, lane, length),
                    Self::read_unsigned(&right, lane, length),
                )
            };
            let value = if subtract { a - b } else { a + b };
            let value = if signed {
                value.clamp(-(1_i128 << (bits - 1)), (1_i128 << (bits - 1)) - 1)
            } else {
                value.clamp(0, (1_i128 << bits) - 1)
            };
            for byte in 0..length {
                result[lane * length + byte] = (value >> (byte * 8)) as u8;
            }
        }
        result
    }

    fn lane_minmax(
        left: [u8; 16],
        right: [u8; 16],
        bits: u8,
        signed: bool,
        maximum: bool,
    ) -> [u8; 16] {
        let length = usize::from(bits / 8);
        let mut result = [0; 16];
        for lane in 0..16 / length {
            let (a, b) = if signed {
                (
                    Self::read_signed(&left, lane, length),
                    Self::read_signed(&right, lane, length),
                )
            } else {
                (
                    Self::read_unsigned(&left, lane, length),
                    Self::read_unsigned(&right, lane, length),
                )
            };
            let value = if (a < b) == maximum { b } else { a };
            for byte in 0..length {
                result[lane * length + byte] = (value >> (byte * 8)) as u8;
            }
        }
        result
    }

    fn read_signed(value: &[u8; 16], lane: usize, length: usize) -> i128 {
        let raw = Self::read_unsigned(value, lane, length);
        let modulus = 1_i128 << (length * 8);
        if raw >= modulus / 2 {
            raw - modulus
        } else {
            raw
        }
    }

    fn read_unsigned(value: &[u8; 16], lane: usize, length: usize) -> i128 {
        (0..length).fold(0_i128, |raw, byte| {
            raw + (i128::from(value[lane * length + byte]) << (byte * 8))
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct OperationCase {
    pub prefix: Option<u8>,
    pub opcode: u16,
    pub kind: Kind,
}

impl OperationCase {
    pub fn encoding(self, destination: u8, source: u8, memory: bool) -> Vec<u8> {
        let mut bytes = encoding(self.prefix, self.opcode, destination, source, memory, false);
        match self.kind {
            Kind::BlendImmediate(control) | Kind::Align(control) => bytes.push(control),
            _ => {}
        }
        bytes
    }

    pub fn all() -> Vec<Self> {
        let mut cases: Vec<_> = [
            (0xdb, Kind::And),
            (0xdf, Kind::AndNot),
            (0xeb, Kind::Or),
            (0xef, Kind::Xor),
            (0xfc, Kind::Add(8)),
            (0xfd, Kind::Add(16)),
            (0xfe, Kind::Add(32)),
            (0xd4, Kind::Add(64)),
            (0xf8, Kind::Sub(8)),
            (0xf9, Kind::Sub(16)),
            (0xfa, Kind::Sub(32)),
            (0xfb, Kind::Sub(64)),
            (0x74, Kind::Equal(8)),
            (0x75, Kind::Equal(16)),
            (0x76, Kind::Equal(32)),
            (0x3829, Kind::Equal(64)),
            (0x64, Kind::Greater(8)),
            (0x65, Kind::Greater(16)),
            (0x66, Kind::Greater(32)),
            (0x3837, Kind::Greater(64)),
            (0x3800, Kind::ShuffleBytes),
            (
                0x3801,
                Kind::Horizontal {
                    bits: 16,
                    subtract: false,
                    saturating: false,
                },
            ),
            (
                0x3802,
                Kind::Horizontal {
                    bits: 32,
                    subtract: false,
                    saturating: false,
                },
            ),
            (
                0x3803,
                Kind::Horizontal {
                    bits: 16,
                    subtract: false,
                    saturating: true,
                },
            ),
            (
                0x3805,
                Kind::Horizontal {
                    bits: 16,
                    subtract: true,
                    saturating: false,
                },
            ),
            (
                0x3806,
                Kind::Horizontal {
                    bits: 32,
                    subtract: true,
                    saturating: false,
                },
            ),
            (
                0x3807,
                Kind::Horizontal {
                    bits: 16,
                    subtract: true,
                    saturating: true,
                },
            ),
            (0x3808, Kind::Sign(8)),
            (0x3809, Kind::Sign(16)),
            (0x380a, Kind::Sign(32)),
            (0x381c, Kind::Abs(8)),
            (0x381d, Kind::Abs(16)),
            (0x381e, Kind::Abs(32)),
            (0x3a0e, Kind::BlendImmediate(0xaa)),
            (0x3a0f, Kind::Align(7)),
            (
                0xda,
                Kind::LaneMinMax {
                    bits: 8,
                    signed: false,
                    maximum: false,
                },
            ),
            (
                0xde,
                Kind::LaneMinMax {
                    bits: 8,
                    signed: false,
                    maximum: true,
                },
            ),
            (
                0xea,
                Kind::LaneMinMax {
                    bits: 16,
                    signed: true,
                    maximum: false,
                },
            ),
            (
                0xee,
                Kind::LaneMinMax {
                    bits: 16,
                    signed: true,
                    maximum: true,
                },
            ),
            (
                0x3838,
                Kind::LaneMinMax {
                    bits: 8,
                    signed: true,
                    maximum: false,
                },
            ),
            (
                0x3839,
                Kind::LaneMinMax {
                    bits: 32,
                    signed: true,
                    maximum: false,
                },
            ),
            (
                0x383a,
                Kind::LaneMinMax {
                    bits: 16,
                    signed: false,
                    maximum: false,
                },
            ),
            (
                0x383b,
                Kind::LaneMinMax {
                    bits: 32,
                    signed: false,
                    maximum: false,
                },
            ),
            (
                0x383c,
                Kind::LaneMinMax {
                    bits: 8,
                    signed: true,
                    maximum: true,
                },
            ),
            (
                0x383d,
                Kind::LaneMinMax {
                    bits: 32,
                    signed: true,
                    maximum: true,
                },
            ),
            (
                0x383e,
                Kind::LaneMinMax {
                    bits: 16,
                    signed: false,
                    maximum: true,
                },
            ),
            (
                0x383f,
                Kind::LaneMinMax {
                    bits: 32,
                    signed: false,
                    maximum: true,
                },
            ),
            (
                0x63,
                Kind::Pack {
                    bits: 8,
                    unsigned: false,
                },
            ),
            (
                0x6b,
                Kind::Pack {
                    bits: 16,
                    unsigned: false,
                },
            ),
            (
                0x67,
                Kind::Pack {
                    bits: 8,
                    unsigned: true,
                },
            ),
            (
                0x382b,
                Kind::Pack {
                    bits: 16,
                    unsigned: true,
                },
            ),
            (
                0xdc,
                Kind::Saturating {
                    bits: 8,
                    signed: false,
                    subtract: false,
                },
            ),
            (
                0xdd,
                Kind::Saturating {
                    bits: 16,
                    signed: false,
                    subtract: false,
                },
            ),
            (
                0xd8,
                Kind::Saturating {
                    bits: 8,
                    signed: false,
                    subtract: true,
                },
            ),
            (
                0xd9,
                Kind::Saturating {
                    bits: 16,
                    signed: false,
                    subtract: true,
                },
            ),
            (
                0xec,
                Kind::Saturating {
                    bits: 8,
                    signed: true,
                    subtract: false,
                },
            ),
            (
                0xed,
                Kind::Saturating {
                    bits: 16,
                    signed: true,
                    subtract: false,
                },
            ),
            (
                0xe8,
                Kind::Saturating {
                    bits: 8,
                    signed: true,
                    subtract: true,
                },
            ),
            (
                0xe9,
                Kind::Saturating {
                    bits: 16,
                    signed: true,
                    subtract: true,
                },
            ),
            (0xe0, Kind::RoundedAverage(8)),
            (0xe3, Kind::RoundedAverage(16)),
            (0xf6, Kind::SumAbsoluteDifference),
            (
                0x60,
                Kind::Interleave {
                    bits: 8,
                    high: false,
                },
            ),
            (
                0x61,
                Kind::Interleave {
                    bits: 16,
                    high: false,
                },
            ),
            (
                0x62,
                Kind::Interleave {
                    bits: 32,
                    high: false,
                },
            ),
            (
                0x6c,
                Kind::Interleave {
                    bits: 64,
                    high: false,
                },
            ),
            (
                0x68,
                Kind::Interleave {
                    bits: 8,
                    high: true,
                },
            ),
            (
                0x69,
                Kind::Interleave {
                    bits: 16,
                    high: true,
                },
            ),
            (
                0x6a,
                Kind::Interleave {
                    bits: 32,
                    high: true,
                },
            ),
            (
                0x6d,
                Kind::Interleave {
                    bits: 64,
                    high: true,
                },
            ),
        ]
        .into_iter()
        .map(|(opcode, kind)| Self {
            prefix: Some(0x66),
            opcode,
            kind,
        })
        .collect();
        for prefix in [None, Some(0x66)] {
            for (opcode, kind) in [
                (0x54, Kind::And),
                (0x55, Kind::AndNot),
                (0x56, Kind::Or),
                (0x57, Kind::Xor),
            ] {
                cases.push(Self {
                    prefix,
                    opcode,
                    kind,
                });
            }
        }
        cases.extend(Self::products());
        cases
    }
}
