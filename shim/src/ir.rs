//! 两种前端真正共享的操作；A64 普通指令保留编码，不展开成 SSA。
#![forbid(unsafe_code)]

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Register {
    Gpr(u8),
    Sp,
    Zero,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Value {
    Register(Register),
    Immediate(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tls {
    Tpidr,
    TpidrReadOnly,
    Fs,
    Gs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Address {
    pub base: Value,
    pub index: Option<(Register, u8)>,
    pub displacement: i64,
    pub address32: bool,
    pub segment: Option<Tls>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ordering {
    A64,
    X64Tso,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Binary {
    Add,
    Sub,
    And,
    Or,
    Xor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flags {
    Preserve,
    A64,
    X64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Condition {
    A64(u8),
    Zero {
        register: Register,
        wide: bool,
        nonzero: bool,
    },
    Bit {
        register: Register,
        bit: u8,
        nonzero: bool,
    },
    X64(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitKind {
    Fallthrough,
    Jump,
    Call,
    Return,
    Syscall,
    InstructionSync,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Operation {
    /// 前端确认无访存/控制流/系统效果；寄存器仍由后端核对。
    A64 {
        word: u32,
        touches: u32,
        sp: bool,
    },
    Move {
        destination: Register,
        source: Value,
        width: Width,
    },
    Binary {
        kind: Binary,
        destination: Option<Register>,
        left: Value,
        right: Value,
        width: Width,
        flags: Flags,
    },
    Address {
        destination: Register,
        address: Address,
        width: Width,
    },
    Load {
        destination: Register,
        address: Address,
        width: Width,
        ordering: Ordering,
    },
    Store {
        source: Value,
        address: Address,
        width: Width,
        ordering: Ordering,
    },
    TlsRead {
        destination: Register,
        slot: Tls,
    },
    TlsWrite {
        source: Register,
        slot: Tls,
    },
    Exit {
        kind: ExitKind,
        target: Value,
        condition: Option<Condition>,
    },
    Nop,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Instruction {
    pub pc: u64,
    pub length: u8,
    pub operation: Operation,
}

impl Instruction {
    pub fn next_pc(&self) -> u64 {
        self.pc.wrapping_add(u64::from(self.length))
    }
}
