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
    /// 紧凑位图，确保 `Target` 内嵌进 `Executable` 不突破缓存行体积预算。
    bits: u16,
}

impl A64Features {
    const BIT_DIT: u16 = 1 << 0;
    const BIT_LSE: u16 = 1 << 1;
    const BIT_AES: u16 = 1 << 2;
    const BIT_PMULL: u16 = 1 << 3;
    const BIT_CRC: u16 = 1 << 4;
    const BIT_LRCPC: u16 = 1 << 5;
    const BIT_LRCPC2: u16 = 1 << 6;
    const BIT_LRCPC3: u16 = 1 << 7;

    const fn set(mut self, mask: u16, enabled: bool) -> Self {
        if enabled {
            self.bits |= mask;
        } else {
            self.bits &= !mask;
        }
        self
    }

    const fn has(self, mask: u16) -> bool {
        (self.bits & mask) != 0
    }

    /// 调用方提供的特性条件；构造不读取当前机器的 HWCAP。
    pub const fn new(dit: bool, lse: bool) -> Self {
        Self { bits: 0 }
            .set(Self::BIT_DIT, dit)
            .set(Self::BIT_LSE, lse)
    }

    pub const fn with_crypto(self, aes: bool, pmull: bool) -> Self {
        self.set(Self::BIT_AES, aes).set(Self::BIT_PMULL, pmull)
    }

    pub const fn aes(self) -> bool {
        self.has(Self::BIT_AES)
    }

    pub const fn pmull(self) -> bool {
        self.has(Self::BIT_PMULL)
    }

    pub const fn with_crc(self, crc: bool) -> Self {
        self.set(Self::BIT_CRC, crc)
    }

    pub const fn crc(self) -> bool {
        self.has(Self::BIT_CRC)
    }

    pub const fn dit(self) -> bool {
        self.has(Self::BIT_DIT)
    }

    pub const fn lse(self) -> bool {
        self.has(Self::BIT_LSE)
    }

    pub const fn with_lrcpc(self, lrcpc: bool, lrcpc2: bool, lrcpc3: bool) -> Self {
        self.set(Self::BIT_LRCPC, lrcpc)
            .set(Self::BIT_LRCPC2, lrcpc2)
            .set(Self::BIT_LRCPC3, lrcpc3)
    }

    pub const fn lrcpc(self) -> bool {
        self.has(Self::BIT_LRCPC)
    }

    pub const fn lrcpc2(self) -> bool {
        self.has(Self::BIT_LRCPC2)
    }

    pub const fn lrcpc3(self) -> bool {
        self.has(Self::BIT_LRCPC3)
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

impl X64TsoMode {
    pub const fn orders_scalar_stores(self) -> bool {
        !matches!(self, Self::Relaxed)
    }

    pub const fn orders_scalar_loads(self) -> bool {
        matches!(self, Self::ScalarTso | Self::Full)
    }

    pub const fn orders_simd(self) -> bool {
        matches!(self, Self::Full)
    }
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
    #[error("guest LRCPC 要求目标提供原生 LRCPC")]
    GuestLrcpcRequiresNative,
    #[error("guest LRCPC2 要求目标提供原生 LRCPC2")]
    GuestLrcpc2RequiresNative,
    #[error("guest LRCPC3 要求目标提供原生 LRCPC3")]
    GuestLrcpc3RequiresNative,
    #[error("实际宿主不满足目标要求的原生 LSE")]
    HostLseUnavailable,
    #[error("实际宿主不满足目标要求的原生 AES")]
    HostAesUnavailable,
    #[error("实际宿主不满足目标要求的原生 PMULL")]
    HostPmullUnavailable,
    #[error("实际宿主不满足目标要求的原生 CRC32")]
    HostCrcUnavailable,
    #[error("实际宿主不满足目标要求的原生 LRCPC")]
    HostLrcpcUnavailable,
    #[error("实际宿主不满足目标要求的原生 LRCPC2")]
    HostLrcpc2Unavailable,
    #[error("实际宿主不满足目标要求的原生 LRCPC3")]
    HostLrcpc3Unavailable,
}

impl Target {
    /// 可以在离线主机上构造目标；不把请求的特性冒充为宿主探测结果。
    pub const fn new(native: A64Features, guest_a64: A64Features) -> Result<Self, TargetError> {
        if guest_a64.dit() && !native.dit() {
            return Err(TargetError::GuestDitRequiresNative);
        }
        if guest_a64.lse() && !native.lse() {
            return Err(TargetError::GuestLseRequiresNative);
        }
        if guest_a64.aes() && !native.aes() {
            return Err(TargetError::GuestAesRequiresNative);
        }
        if guest_a64.pmull() && !native.pmull() {
            return Err(TargetError::GuestPmullRequiresNative);
        }
        if guest_a64.crc() && !native.crc() {
            return Err(TargetError::GuestCrcRequiresNative);
        }
        if guest_a64.lrcpc() && !native.lrcpc() {
            return Err(TargetError::GuestLrcpcRequiresNative);
        }
        if guest_a64.lrcpc2() && !native.lrcpc2() {
            return Err(TargetError::GuestLrcpc2RequiresNative);
        }
        if guest_a64.lrcpc3() && !native.lrcpc3() {
            return Err(TargetError::GuestLrcpc3RequiresNative);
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

    pub const fn x64_avx2_enabled(self) -> bool {
        (self.x64_cpu_features
            & (asl_abi_shim::EXECUTION_CPU_DISABLE_AVX | asl_abi_shim::EXECUTION_CPU_DISABLE_AVX2))
            == 0
    }

    pub const fn x64_supports_isa(self, isa: crate::ir::X64Isa) -> bool {
        match isa {
            crate::ir::X64Isa::Base => true,
            crate::ir::X64Isa::Avx => self.x64_avx_enabled(),
            crate::ir::X64Isa::Avx2 => self.x64_avx2_enabled(),
        }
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
            | if self.guest_a64.dit() {
                Frame::DIT_MASK
            } else {
                0
            }
    }

    /// 执行前核对实际宿主；失败不撤销 guest 承诺或改写目标条件。
    pub const fn validate_host(self, actual: A64Features) -> Result<(), TargetError> {
        if self.native.dit() && !actual.dit() {
            return Err(TargetError::HostDitUnavailable);
        }
        if self.native.lse() && !actual.lse() {
            return Err(TargetError::HostLseUnavailable);
        }
        if self.native.aes() && !actual.aes() {
            return Err(TargetError::HostAesUnavailable);
        }
        if self.native.pmull() && !actual.pmull() {
            return Err(TargetError::HostPmullUnavailable);
        }
        if self.native.crc() && !actual.crc() {
            return Err(TargetError::HostCrcUnavailable);
        }
        if self.native.lrcpc() && !actual.lrcpc() {
            return Err(TargetError::HostLrcpcUnavailable);
        }
        if self.native.lrcpc2() && !actual.lrcpc2() {
            return Err(TargetError::HostLrcpc2Unavailable);
        }
        if self.native.lrcpc3() && !actual.lrcpc3() {
            return Err(TargetError::HostLrcpc3Unavailable);
        }
        Ok(())
    }
}
