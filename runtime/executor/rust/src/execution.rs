//! 执行映像在 shim 内的入口身份。
#![forbid(unsafe_code)]

use crate::source::Isa;
use asl_abi_shim::{
    EXECUTION_CALL, EXECUTION_CALLBACK_RETURN, EXECUTION_ENTER, EXECUTION_ENTER_PACKED,
    EXECUTION_ISA_X64, EXECUTION_RETURN, EXECUTION_SYSCALL_RESTART, EXECUTION_SYSCALL_RESUME,
    ExecutionConfig,
};

/// 执行映像内的入口，由映像偏移决定，不从指令字节推断。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionEntry {
    Enter,
    Return,
    SyscallRestart,
    SyscallResume,
    Call,
    CallbackReturn,
    EnterPacked,
}

impl ExecutionEntry {
    /// 每个执行映像入口所属的 ISA；仅反向回调返回点位于 x64。
    pub const fn isa(self) -> Isa {
        match self {
            Self::CallbackReturn => Isa::X64,
            Self::Enter
            | Self::Return
            | Self::SyscallRestart
            | Self::SyscallResume
            | Self::Call
            | Self::EnterPacked => Isa::A64,
        }
    }
}

/// 绑定在某个 guest 地址上的执行入口；只从显式交付的执行映像生成。
/// 不按值携带 1 KiB `syscall_map`，避免放大每个 `Source` 与产物元数据。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecutionBinding {
    pub entry: ExecutionEntry,
    /// 映像在 guest 中的起始地址。
    pub image: u64,
    pub isa: u32,
    pub nan_mode: u8,
    pub round_mode: u8,
    pub tso_mode: u8,
    pub cpu_features: u32,
    pub bridge_cache: u64,
    pub native_code_bitmap: u64,
    pub native_code_va_limit: u64,
}

impl ExecutionBinding {
    /// 映像中 `offset` 处的入口；按 `native_code_bitmap` 与 `isa` 严格二元分区，
    /// 其余偏移或非当前模式入口均返回 `None`。
    pub fn at(image: u64, offset: u64, config: &ExecutionConfig) -> Option<Self> {
        let entry = if config.native_code_bitmap != 0 {
            match offset as usize {
                EXECUTION_ENTER => ExecutionEntry::Enter,
                EXECUTION_ENTER_PACKED => ExecutionEntry::EnterPacked,
                _ => return None,
            }
        } else {
            let allow_x64_bridge = config.isa & EXECUTION_ISA_X64 != 0;
            match offset as usize {
                EXECUTION_ENTER => ExecutionEntry::Enter,
                EXECUTION_RETURN if allow_x64_bridge => ExecutionEntry::Return,
                EXECUTION_SYSCALL_RESTART if allow_x64_bridge => ExecutionEntry::SyscallRestart,
                EXECUTION_SYSCALL_RESUME if allow_x64_bridge => ExecutionEntry::SyscallResume,
                EXECUTION_CALL if allow_x64_bridge => ExecutionEntry::Call,
                EXECUTION_CALLBACK_RETURN if allow_x64_bridge => ExecutionEntry::CallbackReturn,
                _ => return None,
            }
        };
        Some(Self {
            entry,
            image,
            isa: config.isa,
            nan_mode: config.nan_mode,
            round_mode: config.round_mode,
            tso_mode: config.tso_mode,
            cpu_features: config.cpu_features,
            bridge_cache: config.bridge_cache,
            native_code_bitmap: config.native_code_bitmap,
            native_code_va_limit: config.native_code_va_limit,
        })
    }

    /// bridge 直接调用时 A64 目标函数的返回地址。
    pub const fn return_address(self) -> u64 {
        self.image + EXECUTION_RETURN as u64
    }
}
