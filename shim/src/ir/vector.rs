//! 128位向量数据操作；无浮点求值，不改变整数标志或浮点状态。
use super::{Address, Register, SimdWidth, Width};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorSource {
    Register(u8),
    Memory { address: Address, aligned: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorBinary {
    And,
    AndNot,
    Or,
    Xor,
    Add(Width),
    Sub(Width),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorOp {
    Move {
        destination: u8,
        source: u8,
        width: SimdWidth,
    },
    FromGeneral {
        destination: u8,
        source: Register,
        width: Width,
    },
    ToGeneral {
        destination: Register,
        source: u8,
        width: Width,
    },
    Binary {
        kind: VectorBinary,
        destination: u8,
        left: u8,
        right: VectorSource,
    },
}

impl VectorBinary {
    pub fn evaluate(self, left: [u8; 16], right: [u8; 16]) -> [u8; 16] {
        let width = match self {
            Self::Add(width) | Self::Sub(width) => width,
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
            let value = if matches!(self, Self::Add(_)) {
                a.wrapping_add(b)
            } else {
                a.wrapping_sub(b)
            };
            result[start..start + bytes].copy_from_slice(&value.to_le_bytes()[..bytes]);
        }
        result
    }
}
