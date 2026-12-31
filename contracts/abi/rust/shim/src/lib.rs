#![no_std]
#![forbid(unsafe_code)]

// `/dev/xta64` 的唯一 UAPI（`xta64` = X86 / X64 to A64）。C 头文件由 tools/xta64-bindings
// 生成，Go 常量由 tools/abi-codegen 生成；调用方、Sentry 与 shim 同一构建发布，不保留旧布局。
//
// 调用方打开 `/dev/xta64`，以 `SHIM_PREPARE_EXECUTION` 和 ExecutionConfig 取得执行映像
// FD，再以 PROT_READ | PROT_EXEC 映射。映像提供固定偏移入口：
// - `EXECUTION_ENTER`：`ExecutionEvent enter(const ExecutionStateView*)`
// - `EXECUTION_RETURN`：bridge 直接调用的 A64 返回点
// - `EXECUTION_SYSCALL_RESTART` / `EXECUTION_SYSCALL_RESUME`：直通 x64 SYSCALL 重启/恢复点
// - `EXECUTION_CALL`：`ExecutionEvent call(u64 target_pc, const ExecutionStateView*)`
// - `EXECUTION_CALLBACK_RETURN`：x64 反向回调的哨兵返回点
// - `EXECUTION_ENTER_PACKED`：寄存器直通 x64 入场（x0..x15/q0..q15/x20=pc/x21=rflags/x22=view）
// 入口身份来自映射，同样的字节复制到普通内存只是 UDF。

/// x64 的整数与向量架构状态。GPR 顺序为 x86 编码顺序：
/// RAX、RCX、RDX、RBX、RSP、RBP、RSI、RDI、R8–R15。
/// vectors[0..16] 为 XMM，vectors[16..32] 为 YMM 的高 128 位。
#[repr(C, align(16))]
#[derive(
    Clone,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct ExecutionRegisters {
    pub gpr: [u64; 16],
    pub flags: u64,
    pub pc: u64,
    pub vectors: [[u8; 16]; 32],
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

/// x86/x64 段索引（与 Box64 `_ES.._GS` 及 x86 ModRM 段编码一致）。
pub const EXECUTION_SEG_ES: u8 = 0;
pub const EXECUTION_SEG_CS: u8 = 1;
pub const EXECUTION_SEG_SS: u8 = 2;
pub const EXECUTION_SEG_DS: u8 = 3;
pub const EXECUTION_SEG_FS: u8 = 4;
pub const EXECUTION_SEG_GS: u8 = 5;
pub const EXECUTION_SEG_COUNT: usize = 6;
pub const EXECUTION_SEG_LOAD_LENGTH_SHIFT: u32 = 8;
pub const EXECUTION_SEG_LOAD_SELECTOR_SHIFT: u32 = 16;
pub const EXECUTION_SEG_LOAD_POP_SHIFT: u32 = 32;

/// 解码后的 `ExecutionExit::SegmentLoad` 详情（预提交契约：`pc`、`RSP/ESP` 与
/// `segments.selectors[segment]` 均保持指令执行前状态，调用方校验通过后再提交）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecutionSegmentLoad {
    pub segment: u8,
    pub selector: u16,
    pub length: u8,
    pub pop_bytes: u8,
}

/// 编码 `ExecutionExit::SegmentLoad` 的 `detail` 字段：
/// bits `0..7` 段索引、bits `8..15` 指令长度、bits `16..31` 新 16 位选择子、bits `32..39` 弹栈字节数。
#[inline]
pub const fn encode_segment_load(segment: u8, selector: u16, length: u8, pop_bytes: u8) -> u64 {
    (segment as u64)
        | ((length as u64) << EXECUTION_SEG_LOAD_LENGTH_SHIFT)
        | ((selector as u64) << EXECUTION_SEG_LOAD_SELECTOR_SHIFT)
        | ((pop_bytes as u64) << EXECUTION_SEG_LOAD_POP_SHIFT)
}

/// 解码 `ExecutionExit::SegmentLoad` 的 `detail` 字段。
#[inline]
pub const fn decode_segment_load(detail: u64) -> ExecutionSegmentLoad {
    ExecutionSegmentLoad {
        segment: (detail & 0xff) as u8,
        selector: ((detail >> EXECUTION_SEG_LOAD_SELECTOR_SHIFT) & 0xffff) as u16,
        length: ((detail >> EXECUTION_SEG_LOAD_LENGTH_SHIFT) & 0xff) as u8,
        pop_bytes: ((detail >> EXECUTION_SEG_LOAD_POP_SHIFT) & 0xff) as u8,
    }
}

/// x86/x64 的线程局部存储段基址与 6 个段选择子，不包含 A64 运行时的 TPIDR。
#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct ExecutionSegments {
    pub fs: u64,
    pub gs: u64,
    /// 按 `EXECUTION_SEG_*` 次序保存 ES、CS、SS、DS、FS、GS 当前 16 位选择子。
    pub selectors: [u16; EXECUTION_SEG_COUNT],
    pub reserved: u32,
}

/// x87/MMX 和 SSE 控制状态。status 的四个 16 位字段依次为 FCW、FSW（TOP 位于
/// bits 29:27）、物理寄存顺完整的 FTW（每个物理寄存器 `R[i]` 占 2 位）、FOP；
/// selectors 的低/高 16 位分别为 FCS/FDS。values[i] 为物理寄存器 `R[i]`
/// （`ST(k)` 对应 `values[(TOP + k) & 7]`）：低 10 字节为 80 位扩展精度值，高 6 字节为 0；
/// MMX 写入后 `values[i]` 低 8 字节为 `MMi`、bytes 8..10 为 `0xffff`、高 6 字节为 0。
#[repr(C, align(16))]
#[derive(
    Clone,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct ExecutionFloatingPoint {
    pub status: u64,
    pub selectors: u32,
    pub mxcsr: u32,
    pub ip: u64,
    pub dp: u64,
    pub values: [[u8; 16]; 8],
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

/// 禁用本线程的 x64 高频 SYSCALL 直通（例如启用了 PR_SET_SYSCALL_USER_DISPATCH）。
pub const EXECUTION_VIEW_DISABLE_DIRECT_SYSCALL: u64 = 1 << 0;
/// 调用方声明入场时 `ExecutionRegisters.vectors[16..32]`（YMM 高 128 位）全零。
pub const EXECUTION_VIEW_ZERO_YMM: u64 = 1 << 1;
/// 调用方声明入场时 `FTW == 0xffff` 且 `ExecutionFloatingPoint.values[0..8]` 全零。
pub const EXECUTION_VIEW_ZERO_X87: u64 = 1 << 2;
/// 本次入场以 32 位 x86 保护模式（`Isa::X86`）执行；清零时以 64 位长模式（`Isa::X64`）执行。
pub const EXECUTION_VIEW_MODE_X86: u64 = 1 << 3;
/// 仅用于 `EXECUTION_ENTER_PACKED`（且与 `EXECUTION_VIEW_ZERO_YMM` 互斥）：调用方声明函数跨界
/// 入口与正常 `NativeTarget` 退场时 `YMM0..15[255:128]` 为 volatile，入场零拷贝跳过 256 B 读取，
/// 正常 `NativeTarget` 退场跳过 256 B 写回；任何冷退（`Retry`/`Syscall`/故障）仍按实时值完整写回。
pub const EXECUTION_VIEW_VOLATILE_YMM: u64 = 1 << 4;
pub const EXECUTION_VIEW_FLAGS_MASK: u64 = EXECUTION_VIEW_DISABLE_DIRECT_SYSCALL
    | EXECUTION_VIEW_ZERO_YMM
    | EXECUTION_VIEW_ZERO_X87
    | EXECUTION_VIEW_MODE_X86
    | EXECUTION_VIEW_VOLATILE_YMM;

/// 三段状态各自的 guest 地址，调用期间必须可读写。分开给出，调用方可以直接
/// 使用自己已有的寄存器存储，不必复制到另一个完整状态对象。
#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct ExecutionStateView {
    pub registers: u64,
    pub segments: u64,
    pub floating_point: u64,
    pub flags: u64,
    /// 0 表示禁用；非零指向 4 字节对齐的客体 `u32` 协作打断门铃，入场前 Acquire 读非零即返 `Retry`。
    pub doorbell: u64,
}

/// enter 返回的原因。SYSCALL 的 RIP 指向下一条指令（RCX/R11 已按 SYSCALL 更新），
/// INT3 的 RIP 指向 CC 之后；其余同步异常的 RIP 指向故障指令。
#[repr(u64)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionExit {
    /// 缺页或异步信号已经按 Linux 语义交付；用返回的状态再次调用 enter。
    Retry = 0,
    Syscall = 1,
    Breakpoint = 2,
    /// INT n（n 不为 3）；detail 低 8 位为向量、8..15 位为指令长度。
    Interrupt = 3,
    /// #GP(0)：非 canonical 控制目标或常数地址、特权操作。
    GeneralProtection = 4,
    DivideError = 5,
    /// 未屏蔽的 x87/SSE 浮点异常；detail 为 Linux 的 FPE_* si_code。
    FloatingPoint = 6,
    /// shim 尚未实现的合法 x64 指令；没有另一个执行引擎回退。
    Unsupported = 7,
    /// `EXECUTION_CALL` 发起的 x64 回调正常 `RET` 命中 `EXECUTION_CALLBACK_RETURN` 返回，
    /// `detail` 携带返回值 `RAX`。
    Returned = 8,
    /// x86/x64 写入段寄存器（`MOV Sreg, r/m16` 或 `POP Sreg`）预提交出口：`pc` 指向本指令，
    /// `RSP/ESP` 与 `segments.selectors` 均未修改；`detail` 由 `encode_segment_load` 编码段索引
    /// （bits `0..7`）、指令长度（bits `8..15`）、新 16 位选择子（bits `16..31`）与弹栈字节数
    /// （bits `32..39`，`MOV` 为 0、`POP` 为 2/4/8）。调用方拒绝时直接以当前现场交付 `#GP`，
    /// 接受时提交选择子并按当前 ISA 位宽推进 `pc += length`、`sp += pop_bytes`。
    SegmentLoad = 9,
    /// x64 控制流转移至 `ExecutionConfig.native_code_bitmap` 置位页；`detail` 为目标 A64 PC。
    NativeTarget = 10,
}

/// 按 AAPCS64 由 x0/x1 返回。
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecutionEvent {
    pub exit: ExecutionExit,
    pub detail: u64,
}

/// 直接调用缓存的一项：x64 INT3 地址、槽位读写序锁 `seq`（偶数为稳定快照，奇数为写入中）、
/// 按 SysV x64 -> AAPCS64 整数/指针约定调用的 A64 函数，以及 A64 函数返回后继续执行的 x64
/// 续点（必须是一条 near RET `C3`）。`pc = 0` 表示空槽，`pc = u64::MAX` 表示写占槽。
#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct ExecutionBridge {
    pub pc: u64,
    pub seq: u64,
    pub target: u64,
    pub continuation: u64,
}

/// 调用方提供的直接调用缓存。槽位从 `(pc >> 2) & (SLOTS - 1)` 起线性探测至多
/// PROBES 项；写方先以 `pc = u64::MAX` 占槽并递增 `seq` 至奇数，写入 `target`/`continuation`
/// 后递增 `seq` 至偶数再以 release 发布 `pc`；读方在 `pc` 命中后以 acquire 读偶数 `seq`、
/// 读取 `target`/`continuation` 并在 `dmb ishld` 后复验 `pc` 与 `seq` 未变。未命中时 enter
/// 照常返回 Breakpoint。目标在条目清除前必须保持有效。
/// shim 可以按编译时探测到的槽生成代码，并去掉这些槽所在页的宿主写权限，之后的
/// 写入以写故障发现、重新编译；缓存须按 `EXECUTION_BRIDGE_CACHE_ALIGN` 对齐并独占所在页。
#[repr(C)]
pub struct ExecutionBridgeCache {
    pub slots: [ExecutionBridge; EXECUTION_BRIDGE_SLOTS],
}

pub const EXECUTION_BRIDGE_CACHE_ALIGN: usize = 16384;
pub const EXECUTION_BRIDGE_SLOTS: usize = 4096;
pub const EXECUTION_BRIDGE_PROBES: usize = 8;
pub const EXECUTION_NATIVE_CODE_BITMAP_ALIGN: usize = 4096;

#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExecutionNanMode {
    #[default]
    Native = 0,
    Precise = 1,
}

impl TryFrom<u8> for ExecutionNanMode {
    type Error = u8;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Native),
            1 => Ok(Self::Precise),
            other => Err(other),
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExecutionRoundMode {
    #[default]
    Native = 0,
    Precise = 1,
    IntegerToFloat = 2,
}

impl TryFrom<u8> for ExecutionRoundMode {
    type Error = u8;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Native),
            1 => Ok(Self::Precise),
            2 => Ok(Self::IntegerToFloat),
            other => Err(other),
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExecutionTsoMode {
    #[default]
    Relaxed = 0,
    StoreRelease = 1,
    ScalarTso = 2,
    Full = 3,
}

impl TryFrom<u8> for ExecutionTsoMode {
    type Error = u8;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Relaxed),
            1 => Ok(Self::StoreRelease),
            2 => Ok(Self::ScalarTso),
            3 => Ok(Self::Full),
            other => Err(other),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigError {
    InvalidHeader {
        isa: u32,
        flags: u32,
        nan_mode: u8,
        round_mode: u8,
        tso_mode: u8,
        pad: u8,
        cpu_features: u32,
        bridge_cache: u64,
        native_code_bitmap: u64,
        native_code_va_limit: u64,
    },
    SyscallOutOfRange {
        index: usize,
        entry: u16,
    },
    SyscallMapWithBitmap {
        index: usize,
        entry: u16,
    },
}

impl core::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match *self {
            Self::InvalidHeader {
                isa,
                flags,
                nan_mode,
                round_mode,
                tso_mode,
                pad,
                cpu_features,
                bridge_cache,
                native_code_bitmap,
                native_code_va_limit,
            } => write!(
                f,
                "invalid execution config header: isa={isa:#x} flags={flags:#x} nan_mode={nan_mode} round_mode={round_mode} tso_mode={tso_mode} pad={pad} cpu_features={cpu_features:#x} bridge_cache={bridge_cache:#x} native_code_bitmap={native_code_bitmap:#x} native_code_va_limit={native_code_va_limit:#x}"
            ),
            Self::SyscallOutOfRange { index, entry } => write!(
                f,
                "invalid execution config syscall_map[{index}]={entry} > {EXECUTION_SYSCALL_MAX}"
            ),
            Self::SyscallMapWithBitmap { index, entry } => write!(
                f,
                "execution config syscall_map[{index}]={entry} is forbidden when native_code_bitmap is set"
            ),
        }
    }
}

impl core::error::Error for ConfigError {}

pub const EXECUTION_SYSCALL_SLOTS: usize = 512;
/// `syscall_map[x64_nr] == 0` 表示不直通，交回调用方处理；非零值编码 `a64_nr + 1`
/// （范围 `1..=EXECUTION_SYSCALL_MAX`），使零初始化配置默认安全关闭全部直通。
pub const EXECUTION_SYSCALL_NONE: u16 = 0;
pub const EXECUTION_SYSCALL_MAX: u16 = 1024;

/// `SHIM_PREPARE_EXECUTION` 的输入，映像建立后不变（零值即最优默认）。
/// - `nan_mode`：0 原生、1 精确；
/// - `round_mode`：0 原生、1 精确、2 仅整数转浮点用原生规则；
/// - `tso_mode`：0 Relaxed、1 StoreRelease、2 ScalarTso、3 Full；
/// - `cpu_features`：0 默认（完整 x86-64-v3，受宿主能力约束），bit 0 禁用 AVX/XSAVE 广告，bit 1 禁用 AVX2/FMA 广告；
/// - `bridge_cache`：16 KiB 对齐，与 `native_code_bitmap` 互斥；
/// - `native_code_bitmap`：4 KiB 对齐，仅含 `EXECUTION_ISA_X64` 时允许非零，每 4 KiB 客体页占 1 bit；
/// - `native_code_va_limit`：排他上界；0 表示跟随窗口容量，非零须 4 KiB 对齐且要求 `native_code_bitmap != 0`；
/// - `syscall_map`：按 x64 系统调用号索引，与 `native_code_bitmap` 互斥（非零位图时须全 0）。
#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct ExecutionConfig {
    pub isa: u32,
    pub flags: u32,
    pub nan_mode: u8,
    pub round_mode: u8,
    pub tso_mode: u8,
    pub _pad: u8,
    pub cpu_features: u32,
    pub bridge_cache: u64,
    pub native_code_bitmap: u64,
    pub native_code_va_limit: u64,
    pub syscall_map: [u16; EXECUTION_SYSCALL_SLOTS],
}

impl Default for ExecutionConfig {
    fn default() -> Self {
        Self {
            isa: EXECUTION_ISA_X64,
            flags: 0,
            nan_mode: ExecutionNanMode::Native as u8,
            round_mode: ExecutionRoundMode::Native as u8,
            tso_mode: ExecutionTsoMode::Relaxed as u8,
            _pad: 0,
            cpu_features: EXECUTION_CPU_DEFAULT,
            bridge_cache: 0,
            native_code_bitmap: 0,
            native_code_va_limit: 0,
            syscall_map: [EXECUTION_SYSCALL_NONE; EXECUTION_SYSCALL_SLOTS],
        }
    }
}

impl ExecutionConfig {
    pub const fn encode_syscall(a64_nr: u16) -> u16 {
        assert!(
            a64_nr < EXECUTION_SYSCALL_MAX,
            "a64 syscall number exceeds EXECUTION_SYSCALL_MAX"
        );
        a64_nr + 1
    }

    pub const fn decode_syscall(encoded: u16) -> Option<u16> {
        assert!(
            encoded <= EXECUTION_SYSCALL_MAX,
            "encoded syscall exceeds EXECUTION_SYSCALL_MAX"
        );
        if encoded == EXECUTION_SYSCALL_NONE {
            None
        } else {
            Some(encoded - 1)
        }
    }

    pub fn nan_mode(self) -> Result<ExecutionNanMode, u8> {
        ExecutionNanMode::try_from(self.nan_mode)
    }

    pub fn round_mode(self) -> Result<ExecutionRoundMode, u8> {
        ExecutionRoundMode::try_from(self.round_mode)
    }

    pub fn tso_mode(self) -> Result<ExecutionTsoMode, u8> {
        ExecutionTsoMode::try_from(self.tso_mode)
    }

    pub fn validate(self) -> Result<(), ConfigError> {
        let bridge_overflow = self.bridge_cache != 0
            && self
                .bridge_cache
                .checked_add(core::mem::size_of::<ExecutionBridgeCache>() as u64)
                .is_none();
        let bitmap_invalid = self.native_code_bitmap != 0
            && (!self
                .native_code_bitmap
                .is_multiple_of(EXECUTION_NATIVE_CODE_BITMAP_ALIGN as u64)
                || (self.isa & EXECUTION_ISA_X64) == 0
                || self
                    .native_code_bitmap
                    .checked_add(EXECUTION_NATIVE_CODE_BITMAP_ALIGN as u64)
                    .is_none()
                || self.bridge_cache != 0);
        let va_limit_invalid = self.native_code_va_limit != 0
            && (self.native_code_bitmap == 0
                || !self
                    .native_code_va_limit
                    .is_multiple_of(EXECUTION_NATIVE_CODE_BITMAP_ALIGN as u64));
        if self.isa == 0
            || (self.isa & !EXECUTION_ISA_MASK) != 0
            || self.flags != 0
            || self.nan_mode().is_err()
            || self.round_mode().is_err()
            || self.tso_mode().is_err()
            || self._pad != 0
            || (self.cpu_features & !EXECUTION_CPU_FEATURES_MASK) != 0
            || !self
                .bridge_cache
                .is_multiple_of(EXECUTION_BRIDGE_CACHE_ALIGN as u64)
            || bridge_overflow
            || bitmap_invalid
            || va_limit_invalid
        {
            return Err(ConfigError::InvalidHeader {
                isa: self.isa,
                flags: self.flags,
                nan_mode: self.nan_mode,
                round_mode: self.round_mode,
                tso_mode: self.tso_mode,
                pad: self._pad,
                cpu_features: self.cpu_features,
                bridge_cache: self.bridge_cache,
                native_code_bitmap: self.native_code_bitmap,
                native_code_va_limit: self.native_code_va_limit,
            });
        }
        for (index, &entry) in self.syscall_map.iter().enumerate() {
            if entry > EXECUTION_SYSCALL_MAX {
                return Err(ConfigError::SyscallOutOfRange { index, entry });
            }
            if self.native_code_bitmap != 0 && entry != EXECUTION_SYSCALL_NONE {
                return Err(ConfigError::SyscallMapWithBitmap { index, entry });
            }
        }
        Ok(())
    }
}

pub const EXECUTION_ISA_X64: u32 = 1 << 0;
pub const EXECUTION_ISA_X86: u32 = 1 << 1;
pub const EXECUTION_ISA_MASK: u32 = EXECUTION_ISA_X64 | EXECUTION_ISA_X86;
pub const EXECUTION_NAN_MODES: u8 = 2;
pub const EXECUTION_ROUND_MODES: u8 = 3;
pub const EXECUTION_TSO_MODES: u8 = 4;
pub const EXECUTION_CPU_DEFAULT: u32 = 0;
pub const EXECUTION_CPU_DISABLE_AVX: u32 = 1 << 0;
pub const EXECUTION_CPU_DISABLE_AVX2: u32 = 1 << 1;
pub const EXECUTION_CPU_FEATURES_MASK: u32 = EXECUTION_CPU_DISABLE_AVX | EXECUTION_CPU_DISABLE_AVX2;

/// 映像为 16 KiB 只读文件（兼容 4 KiB 与 16 KiB 宿主页直映）：
/// 首页为固定偏移入口，偏移 `EXECUTION_CONFIG`（4096）处保存建立时的 `ExecutionConfig`。
pub const EXECUTION_IMAGE_SIZE: usize = 16384;
pub const EXECUTION_ENTER: usize = 0;
pub const EXECUTION_RETURN: usize = 4;
pub const EXECUTION_SYSCALL_RESTART: usize = 8;
pub const EXECUTION_SYSCALL_RESUME: usize = 12;
pub const EXECUTION_CALL: usize = 16;
pub const EXECUTION_CALLBACK_RETURN: usize = 20;
pub const EXECUTION_ENTER_PACKED: usize = 24;
pub const EXECUTION_CONFIG: usize = 4096;

/// Linux `_IOW('S', 0, ExecutionConfig)`；成功时返回一个 O_CLOEXEC 的映像 FD。
/// cbindgen:ignore
pub const SHIM_PREPARE_EXECUTION: u32 =
    (1 << 30) | ((core::mem::size_of::<ExecutionConfig>() as u32) << 16) | (0x53 << 8);

const _: () = assert!(core::mem::size_of::<ExecutionRegisters>() == 656);
const _: () = assert!(core::mem::size_of::<ExecutionSegments>() == 32);
const _: () = assert!(core::mem::size_of::<ExecutionFloatingPoint>() == 160);
const _: () = assert!(core::mem::size_of::<ExecutionStateView>() == 40);
const _: () = assert!(core::mem::size_of::<ExecutionBridge>() == 32);
const _: () = assert!(core::mem::size_of::<ExecutionConfig>() == 1064);
const _: () = assert!(
    core::mem::size_of::<ExecutionBridgeCache>().is_multiple_of(EXECUTION_BRIDGE_CACHE_ALIGN)
);
const _: () = assert!(EXECUTION_SYSCALL_RESUME == EXECUTION_SYSCALL_RESTART + 4);
const _: () = assert!(EXECUTION_IMAGE_SIZE.is_multiple_of(16384));
const _: () =
    assert!(EXECUTION_CONFIG + core::mem::size_of::<ExecutionConfig>() <= EXECUTION_IMAGE_SIZE);
const _: () = assert!(EXECUTION_BRIDGE_SLOTS.is_power_of_two());

#[cfg(test)]
mod tests;
