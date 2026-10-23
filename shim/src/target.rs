//! 显式的编译与执行条件，不探测构建主机，也不代表指令已获实现。
//! 当前跟踪 DIT 与原生 LSE 条件，不代表已实现或校验全部 A64 扩展。
#![forbid(unsafe_code)]

use crate::state::Frame;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct A64Features {
    dit: bool,
    lse: bool,
}

impl A64Features {
    /// 调用方提供的特性条件；构造不读取当前机器的 HWCAP。
    pub const fn new(dit: bool, lse: bool) -> Self {
        Self { dit, lse }
    }

    pub const fn dit(self) -> bool {
        self.dit
    }

    pub const fn lse(self) -> bool {
        self.lse
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Target {
    /// 生成代码允许采用的宿主特性，执行机器必须满足这些条件。
    native: A64Features,
    /// A64 guest 已获承诺的特性，与宿主可用特性分别描述。
    guest_a64: A64Features,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TargetError {
    #[error("guest DIT 要求目标提供原生 DIT")]
    GuestDitRequiresNative,
    #[error("实际宿主不满足目标要求的原生 DIT")]
    HostDitUnavailable,
    #[error("guest LSE 要求目标提供原生 LSE；尚未实现软件展开")]
    GuestLseRequiresNative,
    #[error("实际宿主不满足目标要求的原生 LSE")]
    HostLseUnavailable,
}

impl Target {
    /// 可以在离线主机上构造目标；不把请求的特性冒充为宿主探测结果。
    pub const fn new(native: A64Features, guest_a64: A64Features) -> Result<Self, TargetError> {
        if guest_a64.dit && !native.dit {
            return Err(TargetError::GuestDitRequiresNative);
        }
        if guest_a64.lse && !native.lse {
            return Err(TargetError::GuestLseRequiresNative);
        }
        Ok(Self { native, guest_a64 })
    }

    pub const fn native(self) -> A64Features {
        self.native
    }

    pub const fn guest_a64(self) -> A64Features {
        self.guest_a64
    }

    /// 只同步 guest 已获承诺并由执行端托管的位，不导入其余宿主 PSTATE。
    pub const fn a64_pstate_mask(self) -> u64 {
        Frame::NZCV_MASK
            | if self.guest_a64.dit {
                Frame::DIT_MASK
            } else {
                0
            }
    }

    /// 执行前核对实际宿主；失败不撤销 guest 承诺或改写目标条件。
    pub const fn validate_host(self, actual: A64Features) -> Result<(), TargetError> {
        if self.native.dit && !actual.dit {
            return Err(TargetError::HostDitUnavailable);
        }
        if self.native.lse && !actual.lse {
            return Err(TargetError::HostLseUnavailable);
        }
        Ok(())
    }
}
