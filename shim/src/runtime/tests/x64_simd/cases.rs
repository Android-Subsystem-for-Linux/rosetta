//! 模型按无符号整数模运算和逐位真值定义，不调用生产VectorBinary。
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
    Interleave { bits: u8, high: bool },
    Multiply(super::multiply::Product),
}

impl Kind {
    pub fn apply(self, left: [u8; 16], right: [u8; 16]) -> [u8; 16] {
        if let Self::Multiply(kind) = self {
            return kind.apply(left, right);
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
                Self::Multiply(_) => unreachable!("handled before lane arithmetic"),
            };
            for byte in 0..length {
                result[lane * length + byte] = (value >> (byte * 8)) as u8;
            }
        }
        result
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct OperationCase {
    pub prefix: Option<u8>,
    pub opcode: u16,
    pub kind: Kind,
}

impl OperationCase {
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
