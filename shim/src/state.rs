//! 共享后端的寄存器帧；这是独立执行器的状态，不冒充 Box64 的完整 x64emu。
#![forbid(unsafe_code)]

mod control;
mod flags;

pub(crate) use control::{JumpLayout, NativeControl};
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
pub(crate) struct Xta64Resume {
    pub pc: u64,
    pub sp: u64,
    pub flags: u64,
    pub tls: [u64; 4],
    pub fpcr: u64,
    pub fpsr: u64,
}

use crate::{source::Isa, xta64::Xta64Options};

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
    /// 两种 ISA 跳转表的根（[`JumpLayout`]），按 [`Frame::isa_index`] 索引；0 表示
    /// 没有表，出口一律回 Rust。gate 在同一原生调用内切换 ISA 时查另一张表。
    pub(crate) tables: [u64; 2],
    /// `shim_gate_leave` 的宿主地址；xta64 的 ISA 切换出口经它离场。入场写入。
    pub(crate) gate: u64,
    /// `shim_bridge` 的宿主地址：x64 INT3 出口经它尝试 bridge 直接调用，A64 返回点
    /// 经它恢复 x64；条件不满足时转入 gate 或回 Rust。入场写入。
    pub(crate) bridge: u64,
    /// guest 窗口的字节数；gate 只在此范围内读写 x64emu_t。0 表示调用方未提供，
    /// gate 不在原生调用内切换。
    pub(crate) window_size: u64,
    /// 原子排他出口所在产物内的宿主地址，Rust 据此找回续点所属的产物。
    pub(crate) exit_code: u64,
    /// xta64 进入 gate 时 x1 给出的 `Xta64Bridges` guest 地址；进程内不变，ISA 切换
    /// 时保留。从这里到 x87 是一次 x64 会话的状态（[`Frame::X64_SESSION`]）。
    pub(crate) xta64_bridges: u64,
    /// xta64 进入 gate 时 x2 给出的 `Xta64Options`（`to_register` 的编码）；
    /// 与 bridge 登记一样属于进程，ISA 切换和会话离开 Frame 时保留。
    pub(crate) xta64_options: u64,
    /// 使会话状态保持 16 字节的整数倍（汇编以 LDP/STP 成对搬运），不承载数据。
    session_padding: u64,
    /// 当前 xta64 gate 的 x64emu_t guest 地址；不作为 Sentry 载荷导出。A64 Frame 中
    /// 非零表示正处于 bridge 直接调用，调用方的 x64 会话仍留在 Frame（见
    /// [`Frame::X64_SESSION`]）。
    pub(crate) xta64: u64,
    /// x64 执行期间暂存 A64 gate 的恢复点，嵌套 bridge 逐次完整往返。
    pub(crate) xta64_resume: Xta64Resume,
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
}

impl Frame {
    pub const NZCV_MASK: u64 = 0xf000_0000;
    pub const DIT_MASK: u64 = 1 << 24;

    pub fn new(isa: Isa) -> Self {
        Self {
            gpr: [0; 31],
            sp: 0,
            pc: 0,
            flags: if isa == Isa::X64 { 2 } else { 0 },
            tls: [0; 4],
            q: [[0; 16]; 32],
            x87_status: if isa == Isa::X64 {
                0x037f | (0xffff_u64 << 32)
            } else {
                0
            },
            x87_selectors: 0,
            x87_ip: 0,
            x87_dp: 0,
            mxcsr: if isa == Isa::X64 { 0x1f80 } else { 0 },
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
            tables: [0; 2],
            gate: 0,
            bridge: 0,
            window_size: 0,
            exit_code: 0,
            xta64_bridges: 0,
            xta64_options: Xta64Options::BOX64_DEFAULT.to_register(),
            session_padding: 0,
            xta64: 0,
            xta64_resume: Xta64Resume::default(),
            ic_count: 0,
            ic_lines: [0; Self::IC_LINES],
        }
    }

    /// 换成 isa 的初始架构现场。窗口、xta64 的 bridge 登记与选项、本次原生调用的入场
    /// 字段（宿主栈、离场入口、控制字、待处理字、跳转表、gate 与 bridge 入口）不变：
    /// gate 在原生调用内切换 ISA 后仍经同一入场离开。
    pub(crate) fn reset(&mut self, isa: Isa) {
        *self = Self {
            window_base: self.window_base,
            window_size: self.window_size,
            host_sp: self.host_sp,
            entry: self.entry,
            control: self.control,
            pending: self.pending,
            tables: self.tables,
            gate: self.gate,
            bridge: self.bridge,
            xta64_bridges: self.xta64_bridges,
            xta64_options: self.xta64_options,
            ..Self::new(isa)
        };
    }

    /// 执行线程认领一个 Context：架构现场随后从 Context 载入；出口与跨 ISA 调用的
    /// 临时状态不能沿用上一个 Context。正常完成时它们已经清空，这里覆盖异常结束的情形。
    #[cfg(all(
        target_arch = "aarch64",
        any(target_os = "android", target_os = "linux")
    ))]
    pub(crate) fn begin_context(&mut self) {
        self.isa = Self::isa_index(Isa::A64) as u64;
        self.exit = 0;
        self.exit_code = 0;
        self.ic_count = 0;
        self.xta64 = 0;
    }

    pub fn isa(&self) -> Isa {
        if self.isa == 0 { Isa::A64 } else { Isa::X64 }
    }

    /// Frame.isa 的取值，也是 Frame.tables 的下标。
    pub(crate) const fn isa_index(isa: Isa) -> usize {
        match isa {
            Isa::A64 => 0,
            Isa::X64 => 1,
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
    pub const GATE: u32 = core::mem::offset_of!(Self, gate) as u32;
    pub const BRIDGE: u32 = core::mem::offset_of!(Self, bridge) as u32;
    pub const XTA64_BRIDGES: u32 = core::mem::offset_of!(Self, xta64_bridges) as u32;
    pub const XTA64: u32 = core::mem::offset_of!(Self, xta64) as u32;
    pub const XTA64_RESUME: u32 = core::mem::offset_of!(Self, xta64_resume) as u32;
    /// 一次 x64 会话的状态 `[X64_SESSION, X64_SESSION_END)`：bridge 登记、x64emu_t、
    /// A64 gate 恢复点、x87/MMX 与 MXCSR。bridge 直接调用期间它留在 Frame，只有嵌套
    /// gate 进入或 Context 交回 Sentry 会丢失它时才整块存入记录。
    pub const X64_SESSION: u32 = Self::XTA64_BRIDGES;
    pub const X64_SESSION_END: u32 = core::mem::offset_of!(Self, ic_count) as u32;
    pub const EXIT_CODE: u32 = core::mem::offset_of!(Self, exit_code) as u32;
    pub const IC_COUNT: u32 = core::mem::offset_of!(Self, ic_count) as u32;
    pub const IC_LINES_OFFSET: u32 = core::mem::offset_of!(Self, ic_lines) as u32;
    /// 2 的幂：生成码用 TBNZ 检查已满，不改写 guest NZCV。
    pub const IC_LINES: usize = 16;
}

const _: () = assert!(Frame::IC_LINES.is_power_of_two());
// 汇编以 LDP/STP 成对搬运会话状态；bridge.S 的 shim_bridge_copy 按 272 字节展开。
const _: () = assert!(Frame::X64_SESSION_END - Frame::X64_SESSION == 272);
// 生成码以 LDR/STR 的 12 位缩放立即数直接寻址这些字段。
const _: () = assert!((Frame::IC_LINES_OFFSET as usize + Frame::IC_LINES * 8) < 4096 * 8);
