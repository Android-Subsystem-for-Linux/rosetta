//! 执行映像在 shim 内的入口身份。
#![forbid(unsafe_code)]

use shim_abi::{EXECUTION_ENTER, EXECUTION_RETURN, ExecutionConfig};

/// 执行映像内的入口，由映像偏移决定，不从指令字节推断。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionEntry {
    Enter,
    Return,
}

/// 绑定在某个 guest 地址上的执行入口；只从显式交付的执行映像生成。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecutionBinding {
    pub entry: ExecutionEntry,
    /// 映像在 guest 中的起始地址。
    pub image: u64,
    pub config: ExecutionConfig,
}

impl ExecutionBinding {
    /// 映像中 `offset` 处的入口；其余偏移不是入口。
    pub fn at(image: u64, offset: u64, config: ExecutionConfig) -> Option<Self> {
        let entry = match offset as usize {
            EXECUTION_ENTER => ExecutionEntry::Enter,
            EXECUTION_RETURN => ExecutionEntry::Return,
            _ => return None,
        };
        Some(Self {
            entry,
            image,
            config,
        })
    }

    /// bridge 直接调用时 A64 目标函数的返回地址。
    pub const fn return_address(self) -> u64 {
        self.image + EXECUTION_RETURN as u64
    }
}
