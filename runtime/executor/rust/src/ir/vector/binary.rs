//! 128 位向量二元/一元整数与位运算。
use super::VectorMultiply;
use crate::ir::Width;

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
    MultipleSumAbsoluteDifference(u8),
    Multiply(VectorMultiply),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorUnary {
    Abs(Width),
    HorizontalMinPosUnsigned16,
}
