//! 共享后端的寄存器帧；这是独立执行器的状态，不对应任何兼容运行时的私有对象。
#![forbid(unsafe_code)]

mod control;
mod execution;
mod flags;

pub(crate) use control::{JumpLayout, NativeControl};
#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
pub(crate) use execution::ExecutionBridgeRecord;
pub(crate) use execution::ExecutionCall;
pub use flags::InvalidFlags;

#[repr(C)]
#[derive(
    Clone,
    Debug,
    Default,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub(crate) struct CallResume {
    pub pc: u64,
    pub sp: u64,
    pub flags: u64,
    pub tls: [u64; 4],
    pub fpcr: u64,
    pub fpsr: u64,
}

use crate::source::Isa;

#[repr(C, align(16))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub gpr: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    /// A64 承载完整 guest PSTATE，按 Target 同步 NZCV 与可选 DIT；
    /// 其余位保留为 guest 状态，不表示已实现对应执行效果。x64 为 RFLAGS。
    pub flags: u64,
    pub tls: [u64; 4],
    /// x64 延迟标志位的操作数/结果/类型与位宽；冷边界才计算 RFLAGS。
    pub deferred: [u64; 4],
    /// A64为Q0–31；x64为XMM0–15及YMM0–15的高128位。
    pub q: [[u8; 16]; 32],
    pub fpcr: u64,
    pub fpsr: u64,
    pub(crate) window_base: u64,
    pub(crate) exit: u64,
    pub(crate) host_sp: u64,
    pub(crate) entry: u64,
    pub(crate) isa: u64,
    /// 本次原生调用的 NativeControl，入场写入、返回 Rust 后清零。A64 生成码
    /// 运行时硬件 SP 是 guest 栈，只能经 x28 找到它。
    pub(crate) control: u64,
    /// 本执行线程粘滞待处理字（`AtomicU32`）的地址；入场写入。入场（含 gate
    /// 重新入场）读取它决定是否离场，信号处理只置位不离开生成码。
    pub(crate) pending: u64,
    /// 三种 ISA 跳转表的根（[`JumpLayout`]），按 [`Frame::isa_index`] 索引；0 表示
    /// 没有表，出口一律回 Rust。interwork 在同一原生调用内切换 ISA 时查对应表。
    pub(crate) tables: [u64; Isa::COUNT],
    /// `shim_interwork`（或 DIT 下的 `shim_interwork_dit`）的宿主地址：首部为 11 槽
    /// 4 字节分支表，承载 bridge、enter、leave、syscall 分流、callback、packed、位图快查与快进跳板全部原生互调。
    pub(crate) interwork: u64,
    /// 宿主侧只读 `[AtomicU16; EXECUTION_SYSCALL_SLOTS]` 指针；0 表示关闭直通 syscall。
    pub(crate) syscall_map: u64,
    /// guest 窗口的字节数；interwork 只在此范围内读写公开执行状态。0 表示调用方未提供，
    /// interwork 退回 Rust。
    pub(crate) window_size: u64,
    /// 原子排他出口所在产物内的宿主地址，Rust 据此找回续点所属的产物。
    pub(crate) exit_code: u64,
    /// 执行映像入口写入的 bridge 返回地址与直接调用缓存地址，进入时并入 `execution`。
    pub(crate) execution_binding: [u64; 2],
    /// 宿主侧只读 `AtomicU32` 指针（位图：`X64_FEATURE_YMM` | `X64_FEATURE_X87`）。
    pub(crate) x64_features: u64,
    /// 当前执行调用：A64 调用方现场与公开状态视图。`state.registers` 为 0 表示没有
    /// 调用，其余字段无效；A64 Frame 中非零表示正处于 bridge 直接调用，外层调用仍留在 Frame。
    pub(crate) execution: ExecutionCall,
    /// x64 FCW[0..15]、FSW[16..31]、完整FTW[32..47]、FOP[48..63]。
    pub x87_status: u64,
    /// x64 FCS[0..15]与FDS[16..31]；FXSAVE64不导出这两个selector。
    pub x87_selectors: u64,
    pub x87_ip: u64,
    pub x87_dp: u64,
    /// x64 MXCSR的低32位；保留位掩码由当前目标特性决定。
    pub mxcsr: u64,
    /// x64 ST0–7/MM0–7的FXSAVE槽；低10字节是值，其余6字节不导出。
    pub x87: [[u8; 16]; 8],
    /// 已原生执行、尚未交给运行时撤销的 IC IVAU guest 地址。IC 要到后续 DSB
    /// 才算完成，生成码只在 DSB 或暂存区满时退场；每次返回 Rust 都会取空。
    pub(crate) ic_count: u64,
    pub(crate) ic_lines: [u64; Frame::IC_LINES],
    /// 本执行线程三种 ISA 的出口查找缓存（[`JumpLayout::LOOKUP_BITS`]），按
    /// [`Frame::isa_index`] 索引；入场写入。
    pub(crate) lookup: [u64; Isa::COUNT],
    /// 出口查表后填缓存时暂存的表项地址与入口。
    pub(crate) lookup_scratch: [u64; 2],
    /// 本执行线程 16 项 L1D 驻留 `bridge_return` 返回缓存基址；入场写入。
    pub(crate) return_cache: u64,
    /// 本执行线程 32 项 L1D 驻留 x86/x64 `CALL`/`RET` 返回地址栈基址（512 B，64 字节对齐）；入场写入。
    pub(crate) call_stack: u64,
    /// `call_stack` 栈顶字节偏移（`0..=496`，步长 16，按 `& 0x1f0` 回绕）；入场与离场清零。
    pub(crate) call_stack_top: u64,
    /// 本 Frame 中 x86/x64 高半部 YMM（bit 0）与 x87/MMX（bit 1）是否可能非零。
    pub(crate) x64_dirty: u32,
    /// 当前地址空间执行映像授权的 ISA 位掩码（`EXECUTION_ISA_X64` | `EXECUTION_ISA_X86`）。
    pub(crate) allowed_isa: u32,
    /// 冷路径 Rust Helper 跳板（`[0]`）与函数派发表（`[1]`）的宿主地址；入场写入、离场清零。
    pub(crate) helpers: [u64; 2],
    /// x86/x64 段选择子（`0..6` 为 ES/CS/SS/DS/FS/GS，`6..8` 固定为 0 保持 16 字节对齐）。
    pub seg_selectors: [u16; 8],
    /// `ExecutionConfig.native_code_bitmap` 的 guest 地址；0 表示禁用原生代码位图检测。
    pub(crate) native_code_bitmap: u64,
    /// 原生代码位图覆盖的有效排他 VA 上界（已按 `window_size` 钳位）；位图未启用时为 0。
    pub(crate) native_code_va_limit: u64,
    /// 16 KiB 宿主上的 624 MiB 平坦 4 KiB PTE 基址（每 4 KiB guest 页 1 个 `AtomicU64`）；
    /// 4 KiB 宿主恒为 0。入场写入、离场清零。
    pub(crate) page_table: u64,
    /// 跨 4 KiB 边界慢路径全寄存器保存/恢复跳板地址（`shim_soft_mmu_trampoline`）；
    /// 4 KiB 宿主恒为 0。入场写入、离场清零。
    pub(crate) soft_mmu_trampoline: u64,
    /// `SingleStep` 访存指令前写入的原始 guest EA，供 `AliasPool` `SIGBUS` 无损恢复 `si_addr`。
    pub(crate) soft_mmu_ea: u64,
    /// 跨 4 KiB 慢路径与信号单步复用的 16 字节临时数据缓冲。
    pub(crate) soft_mmu_val: [u64; 2],
}

impl Frame {
    pub const NZCV_MASK: u64 = 0xf000_0000;
    pub const DIT_MASK: u64 = 1 << 24;
    /// 地址空间已编译过会读写 YMM 高 128 位的 x64 指令（256 位 VEX / VEXTRACT*128 / XSAVE）。
    pub const X64_FEATURE_YMM: u8 = 1 << 0;
    /// 地址空间已编译过会读写 `Frame.x87` 的 x64 指令（x87 / MMX / FXSAVE / XSAVE）。
    pub const X64_FEATURE_X87: u8 = 1 << 1;
    /// `Frame.x64_dirty` 位图：bit 0 = YMM 高半部可能非零，bit 1 = x87/MMX 可能非零。
    pub const X64_DIRTY_YMM: u8 = 1 << 0;
    pub const X64_DIRTY_X87: u8 = 1 << 1;
    pub const X64_DIRTY_ALL: u8 = Self::X64_DIRTY_YMM | Self::X64_DIRTY_X87;

    pub fn new(isa: Isa) -> Self {
        let x86 = isa.is_x86_family();
        Self {
            gpr: [0; 31],
            sp: 0,
            pc: 0,
            flags: if x86 { 2 } else { 0 },
            tls: [0; 4],
            q: [[0; 16]; 32],
            x87_status: if x86 { 0x037f | (0xffff_u64 << 32) } else { 0 },
            x87_selectors: 0,
            x87_ip: 0,
            x87_dp: 0,
            mxcsr: if x86 { 0x1f80 } else { 0 },
            x87: [[0; 16]; 8],
            fpcr: 0,
            fpsr: 0,
            deferred: [0; 4],
            window_base: 0,
            exit: 0,
            host_sp: 0,
            entry: 0,
            isa: Self::isa_index(isa) as u64,
            control: 0,
            pending: 0,
            tables: [0; Isa::COUNT],
            interwork: 0,
            syscall_map: 0,
            window_size: 0,
            exit_code: 0,
            execution_binding: [0; 2],
            x64_features: 0,
            execution: ExecutionCall::default(),
            ic_count: 0,
            ic_lines: [0; Self::IC_LINES],
            lookup: [0; Isa::COUNT],
            lookup_scratch: [0; 2],
            return_cache: 0,
            call_stack: 0,
            call_stack_top: 0,
            x64_dirty: if x86 {
                0
            } else {
                u32::from(Self::X64_DIRTY_ALL)
            },
            allowed_isa: asl_abi_shim::EXECUTION_ISA_MASK,
            helpers: [0; 2],
            seg_selectors: [0; 8],
            native_code_bitmap: 0,
            native_code_va_limit: 0,
            page_table: 0,
            soft_mmu_trampoline: 0,
            soft_mmu_ea: 0,
            soft_mmu_val: [0; 2],
        }
    }

    /// 执行线程认领一个 Context：架构现场随后从 Context 载入；出口与跨 ISA 调用的
    /// 临时状态不能沿用上一个 Context。正常完成时它们已经清空，这里覆盖异常结束的情形。
    #[cfg(all(
        target_arch = "aarch64",
        any(target_os = "android", target_os = "linux")
    ))]
    pub(crate) fn begin_context(&mut self) {
        self.isa = Self::isa_index(Isa::A64) as u64;
        self.deferred = [0; 4];
        self.exit = 0;
        self.exit_code = 0;
        self.ic_count = 0;
        self.call_stack_top = 0;
        self.execution.state.registers = 0;
        self.x64_dirty = u32::from(Self::X64_DIRTY_ALL);
        self.allowed_isa = 0;
        self.seg_selectors = [0; 8];
        self.native_code_bitmap = 0;
        self.native_code_va_limit = 0;
        self.soft_mmu_ea = 0;
        self.soft_mmu_val = [0; 2];
    }

    pub fn isa(&self) -> Isa {
        match self.isa {
            0 => Isa::A64,
            1 => Isa::X64,
            2 => Isa::X86,
            other => panic!("invalid Frame.isa value: {other}"),
        }
    }

    pub(crate) fn fpcr_from_mxcsr(mxcsr: u64) -> u64 {
        let rounding = [0_u64, 2, 1, 3][((mxcsr >> 13) & 3) as usize];
        (rounding << 22) | ((mxcsr >> 15 & 1) << 24)
    }

    /// Frame.isa 的取值，也是 Frame.tables 与 Frame.lookup 的下标。
    pub(crate) const fn isa_index(isa: Isa) -> usize {
        match isa {
            Isa::A64 => 0,
            Isa::X64 => 1,
            Isa::X86 => 2,
        }
    }

    pub const fn register_offset(index: u8) -> u32 {
        core::mem::offset_of!(Self, gpr) as u32 + index as u32 * 8
    }
    pub const SP: u32 = core::mem::offset_of!(Self, sp) as u32;
    pub const PC: u32 = core::mem::offset_of!(Self, pc) as u32;
    pub const FLAGS: u32 = core::mem::offset_of!(Self, flags) as u32;
    pub const TLS: u32 = core::mem::offset_of!(Self, tls) as u32;
    pub const Q: u32 = core::mem::offset_of!(Self, q) as u32;
    pub const X87_STATUS: u32 = core::mem::offset_of!(Self, x87_status) as u32;
    pub const X87_SELECTORS: u32 = core::mem::offset_of!(Self, x87_selectors) as u32;
    pub const X87_IP: u32 = core::mem::offset_of!(Self, x87_ip) as u32;
    pub const X87_DP: u32 = core::mem::offset_of!(Self, x87_dp) as u32;
    pub const MXCSR: u32 = core::mem::offset_of!(Self, mxcsr) as u32;
    pub const X87: u32 = core::mem::offset_of!(Self, x87) as u32;
    pub const FPCR: u32 = core::mem::offset_of!(Self, fpcr) as u32;
    pub const FPSR: u32 = core::mem::offset_of!(Self, fpsr) as u32;
    pub const DEFERRED: u32 = core::mem::offset_of!(Self, deferred) as u32;
    pub const WINDOW_BASE: u32 = core::mem::offset_of!(Self, window_base) as u32;
    pub const EXIT: u32 = core::mem::offset_of!(Self, exit) as u32;
    pub const HOST_SP: u32 = core::mem::offset_of!(Self, host_sp) as u32;
    pub const ENTRY: u32 = core::mem::offset_of!(Self, entry) as u32;
    pub const ISA: u32 = core::mem::offset_of!(Self, isa) as u32;
    pub const CONTROL: u32 = core::mem::offset_of!(Self, control) as u32;
    pub const PENDING: u32 = core::mem::offset_of!(Self, pending) as u32;
    pub const TABLES: u32 = core::mem::offset_of!(Self, tables) as u32;
    pub const INTERWORK: u32 = core::mem::offset_of!(Self, interwork) as u32;
    pub const SYSCALL_MAP: u32 = core::mem::offset_of!(Self, syscall_map) as u32;
    pub const WINDOW_SIZE: u32 = core::mem::offset_of!(Self, window_size) as u32;
    /// `shim_interwork` / `shim_interwork_dit` 首部 11 槽 4 字节分支跳板表偏移。
    pub const INTERWORK_BRIDGE_CALL: u32 = 0;
    pub const INTERWORK_BRIDGE_DIRECT: u32 = 4;
    pub const INTERWORK_BRIDGE_RETURN: u32 = 8;
    pub const INTERWORK_ENTER: u32 = 12;
    pub const INTERWORK_LEAVE_BREAKPOINT: u32 = 16;
    pub const INTERWORK_SYSCALL: u32 = 20;
    pub const INTERWORK_CALLBACK_CALL: u32 = 24;
    pub const INTERWORK_CALLBACK_RETURN: u32 = 28;
    pub const INTERWORK_ENTER_PACKED: u32 = 32;
    pub const INTERWORK_NATIVE_CHECK: u32 = 36;
    pub const INTERWORK_NATIVE_TRAMPOLINE: u32 = 40;
    pub const EXIT_CODE: u32 = core::mem::offset_of!(Self, exit_code) as u32;
    pub const EXECUTION_BINDING: u32 = core::mem::offset_of!(Self, execution_binding) as u32;
    pub const X64_FEATURES: u32 = core::mem::offset_of!(Self, x64_features) as u32;
    pub const EXECUTION_CALL: u32 = core::mem::offset_of!(Self, execution) as u32;
    pub const IC_COUNT: u32 = core::mem::offset_of!(Self, ic_count) as u32;
    pub const IC_LINES_OFFSET: u32 = core::mem::offset_of!(Self, ic_lines) as u32;
    pub const LOOKUP: u32 = core::mem::offset_of!(Self, lookup) as u32;
    pub const LOOKUP_SCRATCH: u32 = core::mem::offset_of!(Self, lookup_scratch) as u32;
    pub const RETURN_CACHE: u32 = core::mem::offset_of!(Self, return_cache) as u32;
    pub const CALL_STACK: u32 = core::mem::offset_of!(Self, call_stack) as u32;
    pub const CALL_STACK_TOP: u32 = core::mem::offset_of!(Self, call_stack_top) as u32;
    pub const X64_DIRTY: u32 = core::mem::offset_of!(Self, x64_dirty) as u32;
    pub const ALLOWED_ISA: u32 = core::mem::offset_of!(Self, allowed_isa) as u32;
    pub const HELPERS: u32 = core::mem::offset_of!(Self, helpers) as u32;
    pub const HELPER_TABLE: u32 = Self::HELPERS + 8;
    pub const SEG_SELECTORS: u32 = core::mem::offset_of!(Self, seg_selectors) as u32;
    pub const NATIVE_CODE_BITMAP: u32 = core::mem::offset_of!(Self, native_code_bitmap) as u32;
    pub const NATIVE_CODE_VA_LIMIT: u32 = core::mem::offset_of!(Self, native_code_va_limit) as u32;
    pub const PAGE_TABLE: u32 = core::mem::offset_of!(Self, page_table) as u32;
    pub const SOFT_MMU_TRAMPOLINE: u32 = core::mem::offset_of!(Self, soft_mmu_trampoline) as u32;
    pub const SOFT_MMU_EA: u32 = core::mem::offset_of!(Self, soft_mmu_ea) as u32;
    pub const SOFT_MMU_VAL: u32 = core::mem::offset_of!(Self, soft_mmu_val) as u32;
    /// 2 的幂：生成码用 TBNZ 检查已满，不改写 guest NZCV。
    pub const IC_LINES: usize = 16;
}

const _: () = assert!(core::mem::size_of::<Frame>() == 1776);
const _: () = assert!(Frame::IC_LINES.is_power_of_two());
// 生成码以 LDR/STR 的 12 位缩放立即数或 ADD 12 位无符号立即数直接寻址这些字段。
const _: () = assert!((Frame::IC_LINES_OFFSET as usize + Frame::IC_LINES * 8) < 4096 * 8);
const _: () = assert!((Frame::LOOKUP_SCRATCH as usize + 16) < 4096 * 8);
const _: () = assert!((Frame::X64_DIRTY as usize + 4) < 4096 * 4);
const _: () = assert!((Frame::ALLOWED_ISA as usize + 4) < 4096 * 4);
const _: () = assert!((Frame::HELPERS as usize + 16) < 4096 * 8);
const _: () = assert!((Frame::SEG_SELECTORS as usize) < 4096);
const _: () = assert!((Frame::SEG_SELECTORS as usize + 16) < 4096 * 2);
const _: () = assert!(Frame::X64_FEATURES.is_multiple_of(8));
const _: () = assert!(Frame::RETURN_CACHE.is_multiple_of(8));
const _: () = assert!(Frame::CALL_STACK.is_multiple_of(8));
const _: () = assert!((Frame::CALL_STACK as usize + 8) < 4096 * 8);
const _: () = assert!(Frame::CALL_STACK_TOP.is_multiple_of(8));
const _: () = assert!((Frame::CALL_STACK_TOP as usize + 8) < 4096 * 8);
const _: () = assert!(Frame::X64_DIRTY.is_multiple_of(4));
const _: () = assert!(Frame::ALLOWED_ISA.is_multiple_of(4));
const _: () = assert!(Frame::HELPERS.is_multiple_of(8));
const _: () = assert!(Frame::SEG_SELECTORS.is_multiple_of(8));
const _: () = assert!(Frame::NATIVE_CODE_BITMAP.is_multiple_of(8));
const _: () = assert!((Frame::NATIVE_CODE_BITMAP as usize + 8) < 4096 * 8);
const _: () = assert!(Frame::NATIVE_CODE_VA_LIMIT.is_multiple_of(8));
const _: () = assert!((Frame::NATIVE_CODE_VA_LIMIT as usize + 8) < 4096 * 8);
const _: () = assert!(Frame::PAGE_TABLE.is_multiple_of(8));
const _: () = assert!((Frame::PAGE_TABLE as usize + 8) < 4096 * 8);
const _: () = assert!(Frame::SOFT_MMU_TRAMPOLINE.is_multiple_of(8));
const _: () = assert!((Frame::SOFT_MMU_TRAMPOLINE as usize + 8) < 4096 * 8);
const _: () = assert!(Frame::SOFT_MMU_EA.is_multiple_of(8));
const _: () = assert!((Frame::SOFT_MMU_EA as usize + 8) < 4096 * 8);
const _: () = assert!(Frame::SOFT_MMU_VAL.is_multiple_of(8));
const _: () = assert!((Frame::SOFT_MMU_VAL as usize + 16) < 4096 * 8);
