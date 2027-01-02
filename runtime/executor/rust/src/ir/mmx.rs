//! MMX 与 x87 物理槽共享状态的通用、向量和空态操作。
use super::{Address, Operand, VectorOp, Width};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MmxOperation {
    Load {
        destination: u8,
        source: Operand,
        width: Width,
    },
    Store {
        destination: Operand,
        source: u8,
        width: Width,
    },
    MaskByteStore {
        source: u8,
        mask: u8,
        address: Address,
    },
    Move {
        destination: u8,
        source: u8,
    },
    Vector(VectorOp),
    Empty,
}
