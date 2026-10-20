//! 两种前端真正共享的操作；A64 普通指令保留编码，不展开成 SSA。
#![forbid(unsafe_code)]

mod memory;
pub use memory::{
    Address, AddressIndex, Extend, IndexMode, LoadExtension, MemoryAddress, MemoryDirection,
    Ordering, SimdRegisters, SimdWidth,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Register {
    Gpr(u8),
    Sp,
    Zero,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Value {
    Register(Register),
    Immediate(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tls {
    Tpidr,
    TpidrReadOnly,
    Fs,
    Gs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Binary {
    Add,
    Sub,
    And,
    Or,
    Xor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Flags {
    Preserve,
    A64,
    X64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExitKind {
    Fallthrough,
    Jump,
    Call,
    Return,
    Syscall,
    InstructionSync,
    /// A64 访存使用未按 16 字节对齐的逻辑 SP，冷出口转为 SIGBUS。
    StackAlignment,
    /// A64 guest 不具备源指令要求的特性，保留原 PC 并报告 SIGILL。
    UndefinedInstruction = 7,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("非法的执行出口描述")]
pub struct InvalidExit;

impl ExitKind {
    /// 一个对齐的 64 位发布同时包含出口种类和原指令长度；后者用于
    /// 信号打断未提交的 syscall/ISB 时重试，不能猜测 x64 前缀数量。
    pub const fn encode(self, length: u8) -> u64 {
        (self as u64) | ((length as u64) << 8)
    }
    #[inline]
    pub fn decode(value: u64) -> Result<(Self, u8), InvalidExit> {
        if value >> 16 != 0 {
            return Err(InvalidExit);
        }
        let kind = match value & 255 {
            0 => Self::Fallthrough,
            1 => Self::Jump,
            2 => Self::Call,
            3 => Self::Return,
            4 => Self::Syscall,
            5 => Self::InstructionSync,
            6 => Self::StackAlignment,
            7 => Self::UndefinedInstruction,
            _ => return Err(InvalidExit),
        };
        let length = (value >> 8) as u8;
        if length > 15
            || (matches!(kind, Self::Syscall | Self::InstructionSync) && length == 0)
            || (matches!(kind, Self::StackAlignment | Self::UndefinedInstruction) && length != 4)
        {
            return Err(InvalidExit);
        }
        Ok((kind, length))
    }
    pub fn recover_pc(value: u64, next: u64) -> Result<u64, InvalidExit> {
        let (kind, length) = Self::decode(value)?;
        Ok(if matches!(kind, Self::Syscall | Self::InstructionSync) {
            next.wrapping_sub(u64::from(length))
        } else {
            next
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Operation {
    /// 前端确认无访存或控制流，只允许普通数据处理及显式实现的
    /// guest 托管 PSTATE 访问（当前为 DIT）；不能借用其他宿主系统状态。
    /// 寄存器仍由后端核对，托管状态由 Target 对应的执行边界维护。
    A64 {
        word: u32,
        /// 槽位依次对应编码中的 Rd、Rn、Rm、Ra；不是立即数或 SIMD 字段。
        registers: [Option<Register>; 4],
        reads: u8,
        writes: u8,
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
        address: MemoryAddress,
        width: Width,
        extension: LoadExtension,
        ordering: Ordering,
    },
    Store {
        source: Value,
        address: MemoryAddress,
        width: Width,
        ordering: Ordering,
    },
    LoadPair {
        destinations: [Register; 2],
        address: MemoryAddress,
        width: Width,
        extension: LoadExtension,
    },
    StorePair {
        sources: [Register; 2],
        address: MemoryAddress,
        width: Width,
    },
    /// SIMD load 写完整 128 位目标，小宽度访问将高位清零。
    SimdMemory {
        direction: MemoryDirection,
        registers: SimdRegisters,
        address: MemoryAddress,
        width: SimdWidth,
        ordering: Ordering,
    },
    Prefetch {
        address: Address,
        hint: u8,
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

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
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
