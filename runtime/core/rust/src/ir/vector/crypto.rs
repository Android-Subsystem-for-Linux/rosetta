//! x64 AES 与无进位乘法的共享操作描述。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorCryptoBinary {
    Encrypt { last: bool },
    Decrypt { last: bool },
    CarrylessMultiply { left_high: bool, right_high: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorCryptoUnary {
    InverseMixColumns,
    KeyGenAssist(u8),
}
