//! 显式的编译与执行条件，不探测构建主机，也不代表指令已获实现。
//! A64 跟踪 DIT/LSE；x64 显式选择线性地址宽度，不借用宿主地址模型。
#![forbid(unsafe_code)]

use crate::state::Frame;

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum X64AddressWidth {
    Bits48,
    Bits57,
}

impl X64AddressWidth {
    pub const fn bits(self) -> u8 {
        match self {
            Self::Bits48 => 48,
            Self::Bits57 => 57,
        }
    }

    pub const fn is_canonical(self, address: u64) -> bool {
        let shift = 64 - self.bits();
        (((address << shift) as i64) >> shift) as u64 == address
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct A64Features {
    dit: bool,
    lse: bool,
    aes: bool,
    pmull: bool,
    crc: bool,
}

impl A64Features {
    /// 调用方提供的特性条件；构造不读取当前机器的 HWCAP。
    pub const fn new(dit: bool, lse: bool) -> Self {
        Self {
            dit,
            lse,
            aes: false,
            pmull: false,
            crc: false,
        }
    }

    pub const fn with_crypto(mut self, aes: bool, pmull: bool) -> Self {
        self.aes = aes;
        self.pmull = pmull;
        self
    }

    pub const fn aes(self) -> bool {
        self.aes
    }

    pub const fn pmull(self) -> bool {
        self.pmull
    }

    pub const fn with_crc(mut self, crc: bool) -> Self {
        self.crc = crc;
        self
    }

    pub const fn crc(self) -> bool {
        self.crc
    }

    pub const fn dit(self) -> bool {
        self.dit
    }

    pub const fn lse(self) -> bool {
        self.lse
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Target {
    /// 生成代码允许采用的宿主特性，执行机器必须满足这些条件。
    native: A64Features,
    /// A64 guest 已获承诺的特性，与宿主可用特性分别描述。
    guest_a64: A64Features,
    x64_address_width: Option<X64AddressWidth>,
    /// x64 算术与比较按原生指令执行：不提交 MXCSR 异常标志、不交付未屏蔽 `#XM`、
    /// 无效运算产生 A64 默认 NaN。为 false 时走逐条精确路径。
    x64_fast_nan: bool,
    x64_fast_round: X64FastRound,
    x64_tso: X64TsoMode,
    x64_cpu_features: u32,
}

/// x64 内存序（TSO）档位，与 `asl_abi_shim::ExecutionTsoMode` 一一对应。
#[derive(
    serde::Serialize, serde::Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash,
)]
pub enum X64TsoMode {
    #[default]
    Relaxed,
    StoreRelease,
    ScalarTso,
    Full,
}

/// x64 浮点与整数转换、ROUND 系列是否直接用原生指令。
/// 原生路径按跟随 MXCSR 的 FPCR 舍入，结果值（含 x86 的整数 indefinite）与
/// 精确路径相同；MXCSR 异常标志只累计在 FPSR，不交付未屏蔽的 `#XM`。
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum X64FastRound {
    /// 逐条提交 MXCSR 异常标志并交付未屏蔽异常。
    Precise,
    /// 转换与舍入均走原生路径。
    Native,
    /// 仅整数到浮点走原生路径。
    IntegerToFloat,
}

impl X64FastRound {
    pub const fn integer_to_float(self) -> bool {
        !matches!(self, Self::Precise)
    }

    pub const fn float_to_integer(self) -> bool {
        matches!(self, Self::Native)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TargetError {
    #[error("guest DIT 要求目标提供原生 DIT")]
    GuestDitRequiresNative,
    #[error("实际宿主不满足目标要求的原生 DIT")]
    HostDitUnavailable,
    #[error("guest LSE 要求目标提供原生 LSE；尚未实现软件展开")]
    GuestLseRequiresNative,
    #[error("guest AES 要求目标提供原生 AES")]
    GuestAesRequiresNative,
    #[error("guest PMULL 要求目标提供原生 PMULL")]
    GuestPmullRequiresNative,
    #[error("guest CRC32 要求目标提供原生 CRC32")]
    GuestCrcRequiresNative,
    #[error("实际宿主不满足目标要求的原生 LSE")]
    HostLseUnavailable,
    #[error("实际宿主不满足目标要求的原生 AES")]
    HostAesUnavailable,
    #[error("实际宿主不满足目标要求的原生 PMULL")]
    HostPmullUnavailable,
    #[error("实际宿主不满足目标要求的原生 CRC32")]
    HostCrcUnavailable,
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
        if guest_a64.aes && !native.aes {
            return Err(TargetError::GuestAesRequiresNative);
        }
        if guest_a64.pmull && !native.pmull {
            return Err(TargetError::GuestPmullRequiresNative);
        }
        if guest_a64.crc && !native.crc {
            return Err(TargetError::GuestCrcRequiresNative);
        }
        Ok(Self {
            native,
            guest_a64,
            x64_address_width: None,
            x64_fast_nan: true,
            x64_fast_round: X64FastRound::Native,
            x64_tso: X64TsoMode::Relaxed,
            x64_cpu_features: asl_abi_shim::EXECUTION_CPU_DEFAULT,
        })
    }

    pub const fn with_x64_fast_nan(mut self, fast: bool) -> Self {
        self.x64_fast_nan = fast;
        self
    }

    pub const fn x64_fast_nan(self) -> bool {
        self.x64_fast_nan
    }

    pub const fn with_x64_fast_round(mut self, mode: X64FastRound) -> Self {
        self.x64_fast_round = mode;
        self
    }

    pub const fn x64_fast_round(self) -> X64FastRound {
        self.x64_fast_round
    }

    pub const fn with_x64_tso(mut self, mode: X64TsoMode) -> Self {
        self.x64_tso = mode;
        self
    }

    pub const fn x64_tso(self) -> X64TsoMode {
        self.x64_tso
    }

    pub const fn with_x64_cpu_features(mut self, features: u32) -> Self {
        self.x64_cpu_features = features;
        self
    }

    pub const fn x64_cpu_features(self) -> u32 {
        self.x64_cpu_features
    }

    pub const fn x64_avx_enabled(self) -> bool {
        (self.x64_cpu_features & asl_abi_shim::EXECUTION_CPU_DISABLE_AVX) == 0
    }

    /// guest 线性地址模型，与宿主 VA 宽度和窗口容量无关。
    pub const fn with_x64_address_width(mut self, width: X64AddressWidth) -> Self {
        self.x64_address_width = Some(width);
        self
    }

    pub const fn x64_address_width(self) -> Option<X64AddressWidth> {
        self.x64_address_width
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
        if self.native.aes && !actual.aes {
            return Err(TargetError::HostAesUnavailable);
        }
        if self.native.pmull && !actual.pmull {
            return Err(TargetError::HostPmullUnavailable);
        }
        if self.native.crc && !actual.crc {
            return Err(TargetError::HostCrcUnavailable);
        }
        Ok(())
    }
}
