//! 模型按无符号整数模运算和逐位真值定义，不调用生产VectorBinary。
#[derive(Clone, Copy, Debug)]
pub(super) enum Kind {
    And,
    AndNot,
    Or,
    Xor,
    Add(u8),
    Sub(u8),
}

impl Kind {
    pub fn apply(self, left: [u8; 16], right: [u8; 16]) -> [u8; 16] {
        let bits = match self {
            Self::Add(bits) | Self::Sub(bits) => bits,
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
    pub opcode: u8,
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
        cases
    }
}
