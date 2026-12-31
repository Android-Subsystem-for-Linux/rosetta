//! 条件与可精确重试的冷出口；维护地址由完整现场中的原 Xt 取得。

use super::{Register, Width};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Condition {
    A64(u8),
    Zero {
        register: Register,
        width: Width,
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
    /// A64 访存使用未按 16 字节对齐的逻辑 SP，冷出口转为 SIGBUS。
    StackAlignment,
    /// guest 不具备源指令要求的特性或架构禁止该编码，保留原 PC 并报告 SIGILL。
    UndefinedInstruction,
    /// Frame 中暂存的 IC IVAU 行须在继续前交给运行时撤销；由 DSB 在有暂存行时、
    /// 或暂存区已满的 IC 触发。目标 PC 已写入 Frame，冷退场不调整。
    CacheSync,
    /// 真正到达尚未实现的合法指令时报告能力错误；不是 guest SIGILL。
    UnsupportedInstruction,
    /// x64 INT n（n 不为 3）；向量和指令长度随冷出口传递。
    X64Interrupt {
        vector: u8,
        length: u8,
    },
    /// x64 INT3 已保存下一条 RIP；报告 SIGTRAP/TRAP_BRKPT。
    X64Breakpoint,
    /// x64 非 canonical 控制目标或编译期常数数据地址；保留本指令 PC。
    X64GeneralProtection,
    /// x64 除零或商超出目的位宽；保留本指令 PC 并报告 SIGFPE。
    X64DivideError,
    /// x64 未屏蔽的浮点无效操作；保留本指令 PC 并报告 SIGFPE/FPE_FLTINV。
    X64InvalidOperation,
    /// x64 未屏蔽的浮点不精确结果；保留本指令 PC 并报告 SIGFPE/FPE_FLTRES。
    X64InexactResult,
    /// x64 未屏蔽的浮点除零、溢出、下溢和 denormal 操作数。
    X64DivideByZero,
    X64Overflow,
    X64Underflow,
    X64DenormalOperand,
    /// shim 内部的排他单指令请求与完成，不交给 Sentry。
    AtomicBegin,
    AtomicComplete,
    /// 执行映像的 enter 入口；继续位置为调用方 LR，ISA 切换见 interwork.S / runtime::gate。
    ExecutionEnter,
    /// 执行映像的 bridge 返回点；从 A64 栈上的记录恢复 x64，见 interwork.S / runtime::gate。
    ExecutionReturn,
    /// 直通 x64 SYSCALL 遇到 SA_RESTART / ERESTART_RESTARTBLOCK 时的重启入口（PC -= 4）。
    ExecutionSyscallRestart,
    /// 直通 x64 SYSCALL 脱绑/信号返回/Checkpoint 恢复后的续跑入口。
    ExecutionSyscallResume,
    /// 执行映像的反向回调入口：`ExecutionEvent call(u64 target_pc, const ExecutionStateView*)`。
    ExecutionCall,
    /// x64 反向回调的哨兵返回点；x64 RET 命中后向 A64 调用方返回 `ExecutionExit::Returned`。
    ExecutionCallbackReturn,
    /// x86/x64 段寄存器加载预提交出口（`MOV Sreg, r/m16` / `POP Sreg`）：`Frame.pc` 保持本指令，
    /// `RSP/ESP` 与 `seg_selectors` 未提交；携带段编号（0..6）、新选择子、指令长度与弹栈字节数。
    X86SegmentLoad {
        segment: u8,
        selector: u16,
        length: u8,
        pop_bytes: u8,
    },
    /// 寄存器直通 x64 入场（`EXECUTION_ENTER_PACKED`）。
    ExecutionEnterPacked,
    /// x64 转移目标位于 `native_code_bitmap` 置位页；目标 A64 PC 位于 `Frame.pc`。
    ExecutionNativeTarget,
    /// x64 单字节 `INT3` 直接调用桥接冷路径（16 KiB 跨页 / M2 Mixed / 缺页 / DIT）；`Frame.pc` 为 `INT3` PC。
    ExecutionBridgeCall,
    /// x64 14 字节快进跳板慢路径回退（16 KiB 非驻留位图槽或 DIT）；`Frame.pc` 为跳板入口 PC。
    ExecutionNativeTrampoline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("非法的执行出口描述")]
pub struct InvalidExit;

impl ExitKind {
    /// 一次对齐发布包含种类、原指令长度和 INT 向量。
    pub const fn encode(self, length: u8) -> u64 {
        let (kind, register) = match self {
            Self::Fallthrough => (0, 0),
            Self::Jump => (1, 0),
            Self::Call => (2, 0),
            Self::Return => (3, 0),
            Self::Syscall => (4, 0),
            Self::StackAlignment => (6, 0),
            Self::UndefinedInstruction => (7, 0),
            Self::UnsupportedInstruction => (9, 0),
            Self::X64GeneralProtection => (10, 0),
            Self::X64Breakpoint => (23, 0),
            Self::X64Interrupt { vector, .. } => (24, vector as u64),
            Self::X64DivideError => (12, 0),
            Self::X64InvalidOperation => (17, 0),
            Self::X64InexactResult => (18, 0),
            Self::X64DivideByZero => (19, 0),
            Self::X64Overflow => (20, 0),
            Self::X64Underflow => (21, 0),
            Self::X64DenormalOperand => (22, 0),
            Self::AtomicBegin => (13, 0),
            Self::AtomicComplete => (14, 0),
            Self::ExecutionEnter => (15, 0),
            Self::ExecutionReturn => (16, 0),
            Self::ExecutionSyscallRestart => (25, 0),
            Self::ExecutionSyscallResume => (26, 0),
            Self::ExecutionCall => (27, 0),
            Self::ExecutionCallbackReturn => (28, 0),
            Self::X86SegmentLoad {
                segment,
                selector,
                pop_bytes,
                ..
            } => (
                29,
                (segment as u64) | ((selector as u64) << 8) | ((pop_bytes as u64) << 24),
            ),
            Self::ExecutionEnterPacked => (30, 0),
            Self::ExecutionNativeTarget => (31, 0),
            Self::ExecutionBridgeCall => (32, 0),
            Self::ExecutionNativeTrampoline => (33, 0),
            Self::CacheSync => (8, 0),
        };
        kind | ((length as u64) << 8) | (register << 16)
    }

    #[inline]
    pub fn decode(value: u64) -> Result<(Self, u8), InvalidExit> {
        let code = value & 255;
        let extra_invalid = match code {
            24 => value >> 24 != 0,
            29 => value >> 48 != 0,
            _ => value >> 16 != 0,
        };
        if extra_invalid {
            return Err(InvalidExit);
        }
        let kind = match code {
            0 => Self::Fallthrough,
            1 => Self::Jump,
            2 => Self::Call,
            3 => Self::Return,
            4 => Self::Syscall,
            6 => Self::StackAlignment,
            7 => Self::UndefinedInstruction,
            8 => Self::CacheSync,
            9 => Self::UnsupportedInstruction,
            23 => Self::X64Breakpoint,
            24 => Self::X64Interrupt {
                vector: (value >> 16) as u8,
                length: (value >> 8) as u8,
            },
            10 => Self::X64GeneralProtection,
            12 => Self::X64DivideError,
            17 => Self::X64InvalidOperation,
            18 => Self::X64InexactResult,
            19 => Self::X64DivideByZero,
            20 => Self::X64Overflow,
            21 => Self::X64Underflow,
            22 => Self::X64DenormalOperand,
            13 => Self::AtomicBegin,
            14 => Self::AtomicComplete,
            15 => Self::ExecutionEnter,
            16 => Self::ExecutionReturn,
            25 => Self::ExecutionSyscallRestart,
            26 => Self::ExecutionSyscallResume,
            27 => Self::ExecutionCall,
            28 => Self::ExecutionCallbackReturn,
            29 => {
                let segment = ((value >> 16) & 0xff) as u8;
                let pop_bytes = ((value >> 40) & 0xff) as u8;
                if usize::from(segment) >= asl_abi_shim::EXECUTION_SEG_COUNT
                    || !matches!(pop_bytes, 0 | 2 | 4 | 8)
                {
                    return Err(InvalidExit);
                }
                Self::X86SegmentLoad {
                    segment,
                    selector: ((value >> 24) & 0xffff) as u16,
                    length: ((value >> 8) & 0xff) as u8,
                    pop_bytes,
                }
            }
            30 => Self::ExecutionEnterPacked,
            31 => Self::ExecutionNativeTarget,
            32 => Self::ExecutionBridgeCall,
            33 => Self::ExecutionNativeTrampoline,
            _ => return Err(InvalidExit),
        };
        let length = (value >> 8) as u8;
        if length > 15
            || (kind == Self::Syscall && length == 0)
            || (matches!(
                kind,
                Self::UndefinedInstruction
                    | Self::UnsupportedInstruction
                    | Self::X64GeneralProtection
                    | Self::X64Breakpoint
                    | Self::X64DivideError
                    | Self::X64InvalidOperation
                    | Self::X64InexactResult
                    | Self::X64DivideByZero
                    | Self::X64Overflow
                    | Self::X64Underflow
                    | Self::X64DenormalOperand
                    | Self::X64Interrupt { .. }
                    | Self::X86SegmentLoad { .. }
            ) && length == 0)
            || (matches!(
                kind,
                Self::StackAlignment
                    | Self::CacheSync
                    | Self::ExecutionEnter
                    | Self::ExecutionReturn
                    | Self::ExecutionSyscallRestart
                    | Self::ExecutionSyscallResume
                    | Self::ExecutionCall
                    | Self::ExecutionEnterPacked
            ) && length != 4)
            || (matches!(
                kind,
                Self::ExecutionCallbackReturn | Self::ExecutionBridgeCall
            ) && length != 1)
            || (matches!(
                kind,
                Self::ExecutionNativeTarget | Self::ExecutionNativeTrampoline
            ) && length != 0)
        {
            return Err(InvalidExit);
        }
        Ok((kind, length))
    }

    pub fn recover_pc(value: u64, next: u64) -> Result<u64, InvalidExit> {
        let (kind, length) = Self::decode(value)?;
        Ok(if kind == Self::Syscall {
            next.wrapping_sub(u64::from(length))
        } else {
            next
        })
    }
}
