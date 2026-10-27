//! 条件与可精确重试的冷出口；维护地址由完整现场中的原 Xt 取得。

use super::Register;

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
    UndefinedInstruction,
    /// IC IVAU 已在原生执行；原 Xt 未被修改，冷退场从 Frame 读取地址。
    CacheInvalidate {
        address: Register,
    },
    /// 真正到达尚未实现的合法指令时报告能力错误；不是 guest SIGILL。
    UnsupportedInstruction,
    /// x64 非 canonical 控制目标或数据地址；保留本指令 PC。
    X64GeneralProtection,
    /// x64 隐含栈访问越过 canonical 线性地址范围。
    X64StackFault,
    /// x64 除零或商超出目的位宽；保留本指令 PC 并报告 SIGFPE。
    X64DivideError,
    /// shim 内部的排他单指令请求与完成，不交给 Sentry。
    AtomicBegin,
    AtomicComplete,
    /// x64rt 的暂定 A64 进入/恢复门；由 Hosted 在同一任务内完成 ISA 切换。
    X64rtEnter,
    X64rtResume,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("非法的执行出口描述")]
pub struct InvalidExit;

impl ExitKind {
    /// 一次对齐发布包含种类、原指令长度和 IC 的 Xt 编号。IC 未改变输入
    /// GPR，因此不另存维护地址，也不借用 TLS 或延迟标志位。
    pub const fn encode(self, length: u8) -> u64 {
        let (kind, register) = match self {
            Self::Fallthrough => (0, 0),
            Self::Jump => (1, 0),
            Self::Call => (2, 0),
            Self::Return => (3, 0),
            Self::Syscall => (4, 0),
            Self::InstructionSync => (5, 0),
            Self::StackAlignment => (6, 0),
            Self::UndefinedInstruction => (7, 0),
            Self::UnsupportedInstruction => (9, 0),
            Self::X64GeneralProtection => (10, 0),
            Self::X64StackFault => (11, 0),
            Self::X64DivideError => (12, 0),
            Self::AtomicBegin => (13, 0),
            Self::AtomicComplete => (14, 0),
            Self::X64rtEnter => (15, 0),
            Self::X64rtResume => (16, 0),
            Self::CacheInvalidate { address } => (
                8,
                match address {
                    Register::Gpr(index) if index < 31 => index as u64,
                    Register::Zero => 31,
                    // 非法 IR 操作数不能截断为另一个 GPR；decode 必定拒绝。
                    Register::Gpr(_) | Register::HighByte(_) | Register::Sp => 32,
                },
            ),
        };
        kind | ((length as u64) << 8) | (register << 16)
    }

    #[inline]
    pub fn decode(value: u64) -> Result<(Self, u8), InvalidExit> {
        if value >> 21 != 0 || (value & 255 != 8 && value >> 16 != 0) {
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
            8 => Self::CacheInvalidate {
                address: match (value >> 16) as u8 {
                    31 => Register::Zero,
                    index => Register::Gpr(index),
                },
            },
            9 => Self::UnsupportedInstruction,
            10 => Self::X64GeneralProtection,
            11 => Self::X64StackFault,
            12 => Self::X64DivideError,
            13 => Self::AtomicBegin,
            14 => Self::AtomicComplete,
            15 => Self::X64rtEnter,
            16 => Self::X64rtResume,
            _ => return Err(InvalidExit),
        };
        let length = (value >> 8) as u8;
        if length > 15
            || (matches!(kind, Self::Syscall | Self::InstructionSync) && length == 0)
            || (matches!(
                kind,
                Self::X64GeneralProtection | Self::X64StackFault | Self::X64DivideError
            ) && length == 0)
            || (matches!(
                kind,
                Self::StackAlignment
                    | Self::UndefinedInstruction
                    | Self::CacheInvalidate { .. }
                    | Self::UnsupportedInstruction
                    | Self::X64rtEnter
                    | Self::X64rtResume
            ) && length != 4)
        {
            return Err(InvalidExit);
        }
        Ok((kind, length))
    }

    pub fn recover_pc(value: u64, next: u64) -> Result<u64, InvalidExit> {
        let (kind, length) = Self::decode(value)?;
        Ok(
            if matches!(
                kind,
                Self::Syscall | Self::InstructionSync | Self::CacheInvalidate { .. }
            ) {
                next.wrapping_sub(u64::from(length))
            } else {
                next
            },
        )
    }
}
