//! 执行映像入口的调用现场与公开状态的双向转换；调用方现场只保存一次。
use super::{CallResume, Frame};
use crate::source::Isa;
use asl_abi_shim::{
    ExecutionFloatingPoint, ExecutionRegisters, ExecutionSegments, ExecutionStateView,
};

/// 一次 enter 调用：公开状态视图，以及按 AAPCS64 返回调用方时要恢复的现场。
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
pub(crate) struct ExecutionCall {
    pub state: ExecutionStateView,
    /// pc 是调用方的 LR。
    pub resume: CallResume,
    /// x19–x29。
    pub(crate) callee_gpr: [u64; 11],
    /// x18。
    pub(crate) platform: u64,
    /// D8–D15。
    pub(crate) callee_d: [u64; 8],
    pub return_address: u64,
    pub bridge_cache: u64,
    /// bridge 直接调用期间本调用的 A64 栈记录（guest 地址）；没有时为 0。
    pub stack_record: u64,
    /// `EXECUTION_ENTER_PACKED` 的 `view_addr`（非零）；常规 `Enter`/`Call` 为 0。
    pub packed: u64,
}

#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
impl ExecutionCall {
    pub const SIZE: usize = core::mem::size_of::<Self>();
    pub const STACK_STRIDE: u64 = Self::SIZE.next_multiple_of(16) as u64;

    pub const fn image(&self) -> u64 {
        self.return_address
            .wrapping_sub(asl_abi_shim::EXECUTION_RETURN as u64)
    }

    pub const fn syscall_resume_address(&self) -> u64 {
        self.image() + asl_abi_shim::EXECUTION_SYSCALL_RESUME as u64
    }

    pub const fn callee_gpr(&self) -> &[u64; 11] {
        &self.callee_gpr
    }

    pub const fn platform(&self) -> u64 {
        self.platform
    }

    pub const fn callee_d(&self) -> &[u64; 8] {
        &self.callee_d
    }
}

impl Frame {
    /// 保存当前 A64 调用方的返回现场；调用方随后直接把公开寄存器读入本帧。
    pub fn begin_execution(&mut self, state: ExecutionStateView) {
        let [return_address, bridge_cache] = self.execution_binding;
        let call = &mut self.execution;
        call.state = state;
        call.resume = CallResume {
            pc: self.gpr[30],
            sp: self.sp,
            flags: self.flags,
            tls: self.tls,
            fpcr: self.fpcr,
            fpsr: self.fpsr,
        };
        call.callee_gpr.copy_from_slice(&self.gpr[19..30]);
        call.platform = self.gpr[18];
        for (saved, value) in call.callee_d.iter_mut().zip(&self.q[8..16]) {
            *saved = u64::from_le_bytes(value[..8].try_into().expect("D register"));
        }
        call.return_address = return_address;
        call.bridge_cache = bridge_cache;
        call.stack_record = 0;
        call.packed = 0;
    }

    /// 保存 `EXECUTION_ENTER_PACKED` 调用方现场并记录非零 `view_addr`。
    pub fn begin_execution_packed(&mut self, state: ExecutionStateView, view_addr: u64) {
        debug_assert_ne!(view_addr, 0);
        self.begin_execution(state);
        self.execution.packed = view_addr;
    }

    /// 导入失败时仍处于 A64 enter 内。保留重试参数和 AAPCS64 非易失向量低半部。
    #[cfg(all(
        target_arch = "aarch64",
        any(target_os = "android", target_os = "linux")
    ))]
    pub(crate) fn abort_execution_enter(&mut self, argument: u64) {
        self.gpr[0] = argument;
        for (value, saved) in self.q[8..16].iter_mut().zip(self.execution.callee_d) {
            value[..8].copy_from_slice(&saved.to_le_bytes());
        }
        self.execution.state.registers = 0;
    }

    /// 公开寄存器已写入本帧；装入公开的段基址/选择子与浮点状态并切换到目标 x86 家族 ISA。
    pub fn finish_execution(
        &mut self,
        isa: Isa,
        flags: u64,
        pc: u64,
        segments: ExecutionSegments,
        floating: &ExecutionFloatingPoint,
    ) {
        debug_assert!(isa.is_x86_family());
        if isa == Isa::X86 {
            for reg in &mut self.gpr[..8] {
                *reg = u64::from(*reg as u32);
            }
            self.pc = u64::from(pc as u32);
        } else {
            self.pc = pc;
        }
        self.flags = flags;
        self.tls[2] = segments.fs;
        self.tls[3] = segments.gs;
        self.seg_selectors = [0; 8];
        self.seg_selectors[..asl_abi_shim::EXECUTION_SEG_COUNT]
            .copy_from_slice(&segments.selectors);
        self.set_execution_floating_point(floating);
        self.fpcr = Self::fpcr_from_mxcsr(self.mxcsr);
        self.fpsr = 0;
        self.deferred = [0; 4];
        self.isa = Self::isa_index(isa) as u64;
        self.x64_dirty = u32::from(Self::X64_DIRTY_ALL);
    }

    pub fn execution_registers(&self) -> ExecutionRegisters {
        ExecutionRegisters {
            gpr: self.gpr[..16].try_into().expect("x64 GPR bank"),
            flags: self.flags,
            pc: self.pc,
            vectors: self.q,
        }
    }

    pub fn execution_segments(&self) -> ExecutionSegments {
        let mut selectors = [0u16; asl_abi_shim::EXECUTION_SEG_COUNT];
        selectors.copy_from_slice(&self.seg_selectors[..asl_abi_shim::EXECUTION_SEG_COUNT]);
        ExecutionSegments {
            fs: self.tls[2],
            gs: self.tls[3],
            selectors,
            reserved: 0,
        }
    }

    pub fn execution_floating_point(&self) -> ExecutionFloatingPoint {
        ExecutionFloatingPoint {
            status: self.x87_status,
            selectors: self.x87_selectors as u32,
            mxcsr: self.mxcsr as u32,
            ip: self.x87_ip,
            dp: self.x87_dp,
            values: self.x87,
        }
    }

    pub fn set_execution_floating_point(&mut self, floating: &ExecutionFloatingPoint) {
        self.x87_status = floating.status;
        self.x87_selectors = u64::from(floating.selectors);
        self.x87_ip = floating.ip;
        self.x87_dp = floating.dp;
        self.mxcsr = u64::from(floating.mxcsr);
        self.x87 = floating.values;
    }

    /// 返回调用方：常规调用按 AAPCS64 以 x0/x1 返回事件并恢复 callee-saved；
    /// `EXECUTION_ENTER_PACKED`（`call.packed != 0`）保持 x0..x15、q0..q15 不动，
    /// 并以 `x19=exit, x20=detail, x21=rflags, x22=view_addr` 返回。
    pub fn resume_execution(&mut self, exit: u64, detail: u64) {
        let x64_flags = self.flags;
        let call = &self.execution;
        let packed_view = call.packed;
        self.pc = call.resume.pc;
        self.sp = call.resume.sp;
        self.flags = call.resume.flags;
        self.tls = call.resume.tls;
        self.fpcr = call.resume.fpcr;
        self.fpsr = call.resume.fpsr;
        self.gpr[18] = call.platform;
        self.gpr[30] = call.resume.pc;
        if packed_view != 0 {
            self.gpr[27] = call.callee_gpr[8];
            self.gpr[28] = call.callee_gpr[9];
            self.gpr[19] = exit;
            self.gpr[20] = detail;
            self.gpr[21] = x64_flags;
            self.gpr[22] = packed_view;
        } else {
            self.gpr[19..30].copy_from_slice(&call.callee_gpr);
            for (value, saved) in self.q[8..16].iter_mut().zip(call.callee_d) {
                value[..8].copy_from_slice(&saved.to_le_bytes());
            }
            self.gpr[0] = exit;
            self.gpr[1] = detail;
        }
        self.isa = Self::isa_index(Isa::A64) as u64;
        self.execution.state.registers = 0;
        self.execution.packed = 0;
        self.x64_dirty = u32::from(Self::X64_DIRTY_ALL);
    }
}

/// bridge 直接调用期间放在 A64 栈上的框架私有记录；`shim_bridge` 与
/// [`Frame::finish_execution_bridge`] 共用此布局。
#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
#[repr(C, align(16))]
#[derive(zerocopy::FromBytes, zerocopy::KnownLayout, zerocopy::Immutable)]
pub(crate) struct ExecutionBridgeRecord {
    /// INT3 条目的 x64 续点。
    pub rip: u64,
    pub flags: u64,
    /// FPSR 不保存：两侧共用，与 Box64 的 call_n 相同。
    pub fpcr: u64,
    /// FS/GS 基址；A64 执行期间的 Sentry 往返只保留 A64 架构现场。
    pub segments: [u64; 2],
    /// SysV x64 被调用方保存的 GPR，次序见 [`Self::CALLEE_SAVED`]。
    pub gpr: [u64; 7],
    /// 只有外层调用离开 Frame（嵌套 enter 或 Context 交回 Sentry）时才写这两段。
    pub call: ExecutionCall,
    pub floating: ExecutionFloatingPoint,
}

#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
impl ExecutionBridgeRecord {
    pub const SIZE: usize = core::mem::size_of::<Self>();
    /// RBX、RSP、RBP、R12–R15。
    pub const CALLEE_SAVED: [usize; 7] = [3, 4, 5, 12, 13, 14, 15];
}

#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
impl Frame {
    /// bridge 直接调用从 A64 返回：x0/x1 是 RAX/RDX，被调用方保存的 GPR 取自记录，
    /// 其余 GPR 与全部向量寄存器保持 A64 返回时的值（SysV 中都由调用方保存）；
    /// x19–x22 按 AAPCS64 保持了 x64 的延迟标志记录。外层调用仍在 Frame 中时原样
    /// 保留，否则从记录恢复。
    pub(crate) fn finish_execution_bridge(&mut self, record: &ExecutionBridgeRecord) {
        self.deferred.copy_from_slice(&self.gpr[19..23]);
        for (slot, &index) in ExecutionBridgeRecord::CALLEE_SAVED.iter().enumerate() {
            self.gpr[index] = record.gpr[slot];
        }
        self.gpr[2] = self.gpr[1];
        self.pc = record.rip;
        self.flags = record.flags;
        self.fpcr = record.fpcr;
        self.tls[2..4].copy_from_slice(&record.segments);
        if self.execution.state.registers != 0 {
            self.x87_selectors = u64::from(self.x87_selectors as u32);
            self.mxcsr = u64::from(self.mxcsr as u32);
            self.execution.stack_record = 0;
        } else {
            self.set_execution_floating_point(&record.floating);
            self.execution = ExecutionCall {
                stack_record: 0,
                ..record.call.clone()
            };
        }
        self.isa = Self::isa_index(Isa::X64) as u64;
        self.x64_dirty = u32::from(Self::X64_DIRTY_ALL);
    }
}

const _: () = assert!(core::mem::size_of::<ExecutionCall>() == 304);
#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
const _: () = assert!(ExecutionBridgeRecord::SIZE == 560);
