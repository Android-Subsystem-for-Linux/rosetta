//! 128位向量数据操作；无浮点求值，不改变整数标志或浮点状态。
use super::{Address, Register, SimdWidth, Width};

mod multiply;
mod shift;
pub use multiply::VectorMultiply;
pub use shift::{VectorCount, VectorShift};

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
    Equal(Width),
    GreaterSigned(Width),
    Interleave { width: Width, high: bool },
    Multiply(VectorMultiply),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorShuffle {
    Dwords,
    LowWords,
    HighWords,
    PackedSingles,
    PackedDoubles,
}

impl VectorShuffle {
    pub const fn width(self) -> Width {
        match self {
            Self::Dwords | Self::PackedSingles => Width::Word,
            Self::LowWords | Self::HighWords => Width::Half,
            Self::PackedDoubles => Width::Double,
        }
    }

    pub const fn first(self) -> u8 {
        if matches!(self, Self::HighWords) {
            4
        } else {
            0
        }
    }

    pub fn evaluate(self, left: [u8; 16], source: [u8; 16], control: u8) -> [u8; 16] {
        let bytes = usize::from(self.width().bits() / 8);
        if matches!(self, Self::PackedSingles | Self::PackedDoubles) {
            let (lanes, bits) = if self == Self::PackedSingles {
                (4, 2)
            } else {
                (2, 1)
            };
            let mut result = [0; 16];
            for lane in 0..lanes {
                let input = if lane < lanes / 2 { left } else { source };
                let from = usize::from((control >> (lane * bits)) & ((1 << bits) - 1));
                result[lane * bytes..(lane + 1) * bytes]
                    .copy_from_slice(&input[from * bytes..(from + 1) * bytes]);
            }
            return result;
        }
        let first = usize::from(self.first());
        let mut result = source;
        for lane in 0..4 {
            let from = first + usize::from((control >> (lane * 2)) & 3);
            result[(first + lane) * bytes..(first + lane + 1) * bytes]
                .copy_from_slice(&source[from * bytes..(from + 1) * bytes]);
        }
        result
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorOp {
    Shift {
        kind: VectorShift,
        destination: u8,
        count: VectorCount,
    },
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
    Mask {
        destination: Register,
        source: u8,
        width: Width,
    },
    Shuffle {
        kind: VectorShuffle,
        destination: u8,
        source: VectorSource,
        control: u8,
    },
    Binary {
        kind: VectorBinary,
        destination: u8,
        left: u8,
        right: VectorSource,
    },
    PartialMemory {
        direction: super::MemoryDirection,
        register: u8,
        address: Address,
        high: bool,
    },
}

impl VectorBinary {
    pub fn evaluate(self, left: [u8; 16], right: [u8; 16]) -> [u8; 16] {
        let width = match self {
            Self::Multiply(kind) => return kind.evaluate(left, right),
            Self::Interleave { width, high } => return Self::interleave(left, right, width, high),
            Self::Add(width)
            | Self::Sub(width)
            | Self::Equal(width)
            | Self::GreaterSigned(width) => width,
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
                _ => unreachable!("lane arithmetic and comparison"),
            };
            result[start..start + bytes].copy_from_slice(&value.to_le_bytes()[..bytes]);
        }
        result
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
