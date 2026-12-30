//! 前端与后端共享的基础值、寄存器、宽度与标志模式类型。

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Width {
    Byte,
    Half,
    Word,
    Double,
}

impl Width {
    pub const fn bits(self) -> u8 {
        match self {
            Self::Byte => 8,
            Self::Half => 16,
            Self::Word => 32,
            Self::Double => 64,
        }
    }

    pub const fn mask(self) -> u64 {
        u64::MAX >> (64 - self.bits())
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Register {
    Gpr(u8),
    /// x64 AH/CH/DH/BH：同号 GPR 的位 8..15。
    HighByte(u8),
    Sp,
    Zero,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Value {
    Register(Register),
    Immediate(u64),
    GuestPc(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Operand {
    Value(Value),
    Memory(super::Address),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BinaryDestination {
    Register(Register),
    /// 写回左侧内存操作数，不重复保存同一有效地址。
    LeftMemory,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tls {
    Tpidr,
    TpidrReadOnly,
    Fs,
    Gs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StringKind {
    Move,
    Store,
    Load,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompareStringKind {
    Compare,
    Scan,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompareRepeat {
    Equal,
    NotEqual,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Flags {
    Preserve,
    A64,
    X64,
}
