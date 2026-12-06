//! MMX 与 x87 物理槽共享状态的通用、向量和空态操作。
use super::{Operand, VectorOp, Width};

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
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
    Move {
        destination: u8,
        source: u8,
    },
    Vector(VectorOp),
    Empty,
}
