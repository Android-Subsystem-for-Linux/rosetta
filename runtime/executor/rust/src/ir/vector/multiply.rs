//! 整数向量乘积的取位、偶数lane扩宽和成对加和；所有结果按目标宽度回绕。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorMultiply {
    Low16,
    Low32,
    HighSigned16,
    HighUnsigned16,
    EvenSigned32,
    EvenUnsigned32,
    PairAddSigned16,
    RoundedHighSigned16,
    PairAddUnsignedSigned8Saturating,
}
