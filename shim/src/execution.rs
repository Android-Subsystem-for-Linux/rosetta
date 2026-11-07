//! `/dev/shim` 执行接口的契约与 shim 内部的入口身份；不包含兼容运行时的私有对象。
#![forbid(unsafe_code)]

include!(concat!(env!("CARGO_MANIFEST_DIR"), "/abi/execution.rs"));

use crate::target::{Target, X64FastRound};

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

impl ExecutionConfig {
    pub fn validate(self) -> Result<(), String> {
        if self.isa != EXECUTION_ISA_X64
            || self.nan_mode >= EXECUTION_NAN_MODES
            || self.round_mode >= EXECUTION_ROUND_MODES
            || !self.bridge_cache.is_multiple_of(8)
        {
            return Err(format!("invalid execution config: {self:?}"));
        }
        Ok(())
    }

    /// x64 产物的编译条件：`base` 加上本配置的浮点规则。
    pub fn target(self, base: Target) -> Target {
        base.with_x64_fast_nan(self.nan_mode != 0)
            .with_x64_fast_round(match self.round_mode {
                0 => X64FastRound::Precise,
                1 => X64FastRound::Native,
                _ => X64FastRound::IntegerToFloat,
            })
    }
}

impl Default for ExecutionRegisters {
    fn default() -> Self {
        Self {
            gpr: [0; 16],
            flags: 2,
            pc: 0,
            vectors: [[0; 16]; 32],
        }
    }
}

impl Default for ExecutionFloatingPoint {
    fn default() -> Self {
        Self {
            status: 0x037f | (0xffff << 32),
            selectors: 0,
            mxcsr: 0x1f80,
            ip: 0,
            dp: 0,
            values: [[0; 16]; 8],
        }
    }
}

const _: () = assert!(core::mem::size_of::<ExecutionRegisters>() == 656);
const _: () = assert!(core::mem::size_of::<ExecutionFloatingPoint>() == 160);
const _: () = assert!(core::mem::size_of::<ExecutionConfig>() == 16);
const _: () =
    assert!(EXECUTION_CONFIG + core::mem::size_of::<ExecutionConfig>() <= EXECUTION_IMAGE_SIZE);
const _: () = assert!(EXECUTION_BRIDGE_SLOTS.is_power_of_two());
