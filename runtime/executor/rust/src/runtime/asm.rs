//! 宿主 ABI 与固定寄存器契约；偏移从 Rust 布局生成。
use crate::{
    ir::ExitKind,
    source::Isa,
    state::{ExecutionBridgeRecord, ExecutionCall, Frame, JumpLayout, NativeControl},
};
use asl_abi_shim::{
    EXECUTION_BRIDGE_PROBES, EXECUTION_BRIDGE_SLOTS, EXECUTION_SYSCALL_SLOTS, ExecutionBridge,
    ExecutionExit, ExecutionFloatingPoint, ExecutionRegisters, ExecutionSegments,
    ExecutionStateView,
};

pub(super) const INTERRUPTED: u64 = u64::MAX;

core::arch::global_asm!(
concat!(
    include_str!("asm/macros.S"),
    include_str!("asm/entry.S"),
    "\n",
    include_str!("asm/helper.S"),
),
host_sp = const Frame::HOST_SP, entry = const Frame::ENTRY, fpcr = const Frame::FPCR, fpsr = const Frame::FPSR, flags = const Frame::FLAGS, q = const Frame::Q, isa = const Frame::ISA, deferred = const Frame::DEFERRED, window_base = const Frame::WINDOW_BASE,
sp = const Frame::SP, control = const Frame::CONTROL, pending = const Frame::PENDING,
interwork = const Frame::INTERWORK, helper_table = const Frame::HELPER_TABLE, exit_code = const Frame::EXIT_CODE,
);
core::arch::global_asm!(include_str!("asm/source.S"));
core::arch::global_asm!(
concat!(
    include_str!("asm/interwork.S"),
    "\n",
    include_str!("asm/interwork_entry.S"),
    "\n",
    include_str!("asm/interwork_callback.S"),
),
entry = const Frame::ENTRY, pc = const Frame::PC, isa = const Frame::ISA,
flags = const Frame::FLAGS, tables = const Frame::TABLES, pending = const Frame::PENDING,
exit = const Frame::EXIT, ic_count = const Frame::IC_COUNT, host_sp = const Frame::HOST_SP,
tls = const Frame::TLS, q = const Frame::Q, window_size = const Frame::WINDOW_SIZE,
syscall_map = const Frame::SYSCALL_MAP, execution_binding = const Frame::EXECUTION_BINDING,
x87_status = const Frame::X87_STATUS, x87_selectors = const Frame::X87_SELECTORS,
x87_ip = const Frame::X87_IP, x87 = const Frame::X87, mxcsr = const Frame::MXCSR,
call = const Frame::EXECUTION_CALL,
view_segments = const core::mem::offset_of!(ExecutionStateView, segments),
view_floating = const core::mem::offset_of!(ExecutionStateView, floating_point),
view_flags = const Frame::EXECUTION_CALL + core::mem::offset_of!(ExecutionStateView, flags) as u32,
cache = const Frame::EXECUTION_CALL + core::mem::offset_of!(ExecutionCall, bridge_cache) as u32,
stack_record = const Frame::EXECUTION_CALL + core::mem::offset_of!(ExecutionCall, stack_record) as u32,
return_address = const Frame::EXECUTION_CALL + core::mem::offset_of!(ExecutionCall, return_address) as u32,
resume_sp = const Frame::EXECUTION_CALL + core::mem::offset_of!(ExecutionCall, resume.sp) as u32,
resume_flags = const Frame::EXECUTION_CALL + core::mem::offset_of!(ExecutionCall, resume.flags) as u32,
resume_fpcr = const Frame::EXECUTION_CALL + core::mem::offset_of!(ExecutionCall, resume.fpcr) as u32,
call_resume_pc = const core::mem::offset_of!(ExecutionCall, resume.pc),
call_resume_flags = const core::mem::offset_of!(ExecutionCall, resume.flags),
call_resume_tls = const core::mem::offset_of!(ExecutionCall, resume.tls),
call_resume_fpcr = const core::mem::offset_of!(ExecutionCall, resume.fpcr),
call_callee_gpr = const core::mem::offset_of!(ExecutionCall, callee_gpr),
call_callee_d = const core::mem::offset_of!(ExecutionCall, callee_d),
call_return_address = const core::mem::offset_of!(ExecutionCall, return_address),
call_stack_record = const core::mem::offset_of!(ExecutionCall, stack_record),
record_size = const ExecutionBridgeRecord::SIZE,
record_rip = const core::mem::offset_of!(ExecutionBridgeRecord, rip),
record_flags = const core::mem::offset_of!(ExecutionBridgeRecord, flags),
record_fpcr = const core::mem::offset_of!(ExecutionBridgeRecord, fpcr),
record_segments = const core::mem::offset_of!(ExecutionBridgeRecord, segments),
record_gpr = const core::mem::offset_of!(ExecutionBridgeRecord, gpr),
record_call = const core::mem::offset_of!(ExecutionBridgeRecord, call),
record_floating = const core::mem::offset_of!(ExecutionBridgeRecord, floating),
view_size = const core::mem::size_of::<ExecutionStateView>(),
registers_size = const core::mem::size_of::<ExecutionRegisters>(),
segments_size = const core::mem::size_of::<ExecutionSegments>(),
floating_size = const core::mem::size_of::<ExecutionFloatingPoint>(),
registers_gpr = const core::mem::offset_of!(ExecutionRegisters, gpr),
registers_pc = const core::mem::offset_of!(ExecutionRegisters, pc),
slot_bits = const EXECUTION_BRIDGE_SLOTS.trailing_zeros(), slot_mask = const EXECUTION_BRIDGE_SLOTS - 1,
probes = const EXECUTION_BRIDGE_PROBES,
syscall_slots = const EXECUTION_SYSCALL_SLOTS,
guest_bits = const JumpLayout::GUEST_BITS, root_shift = const JumpLayout::ROOT_SHIFT, root_bits = const JumpLayout::ROOT_BITS,
a64_leaf_shift = const JumpLayout::leaf_shift(Isa::A64), a64_leaf_bits = const JumpLayout::leaf_bits(Isa::A64),
x64_leaf_shift = const JumpLayout::leaf_shift(Isa::X64), x64_leaf_bits = const JumpLayout::leaf_bits(Isa::X64),
x86_leaf_shift = const JumpLayout::leaf_shift(Isa::X86), x86_leaf_bits = const JumpLayout::leaf_bits(Isa::X86),
lookup = const Frame::LOOKUP, lookup_bits = const JumpLayout::LOOKUP_BITS,
return_cache = const Frame::RETURN_CACHE,
x64_features = const Frame::X64_FEATURES,
x64_dirty = const Frame::X64_DIRTY,
allowed_isa = const Frame::ALLOWED_ISA,
seg_selectors = const Frame::SEG_SELECTORS,
view_flags_mask = const asl_abi_shim::EXECUTION_VIEW_FLAGS_MASK,
callback_view_flags_mask = const (asl_abi_shim::EXECUTION_VIEW_FLAGS_MASK & !asl_abi_shim::EXECUTION_VIEW_MODE_X86),
view_zero_ymm_bit = const asl_abi_shim::EXECUTION_VIEW_ZERO_YMM.trailing_zeros(),
view_zero_x87_bit = const asl_abi_shim::EXECUTION_VIEW_ZERO_X87.trailing_zeros(),
view_mode_x86_bit = const asl_abi_shim::EXECUTION_VIEW_MODE_X86.trailing_zeros(),
isa_x64_bit = const asl_abi_shim::EXECUTION_ISA_X64.trailing_zeros(),
feature_ymm_bit = const Frame::X64_FEATURE_YMM.trailing_zeros(),
feature_x87_bit = const Frame::X64_FEATURE_X87.trailing_zeros(),
feature_ymm_hi_bit = const (32 + Frame::X64_FEATURE_YMM.trailing_zeros()),
feature_x87_hi_bit = const (32 + Frame::X64_FEATURE_X87.trailing_zeros()),
dirty_ymm_bit = const Frame::X64_DIRTY_YMM.trailing_zeros(),
dirty_x87_bit = const Frame::X64_DIRTY_X87.trailing_zeros(),
dirty_ymm_mask = const Frame::X64_DIRTY_YMM,
dirty_x87_mask = const Frame::X64_DIRTY_X87,
dirty_all = const Frame::X64_DIRTY_ALL,
breakpoint_1 = const ExitKind::X64Breakpoint.encode(1),
execution_enter = const ExitKind::ExecutionEnter.encode(4),
execution_return = const ExitKind::ExecutionReturn.encode(4),
execution_call = const ExitKind::ExecutionCall.encode(4),
execution_callback_return = const ExitKind::ExecutionCallbackReturn.encode(1),
exit_syscall = const ExecutionExit::Syscall as u64,
exit_breakpoint = const ExecutionExit::Breakpoint as u64,
exit_returned = const ExecutionExit::Returned as u64,
callback_return_delta = const (asl_abi_shim::EXECUTION_CALLBACK_RETURN - asl_abi_shim::EXECUTION_RETURN) as u32,
);
// interwork 汇编以 xzr 写出 Fallthrough；记录首尾两次读取覆盖整块；外层调用按 18 对搬运。
const _: () = assert!(ExitKind::Fallthrough.encode(0) == 0);
const _: () = assert!(ExecutionBridgeRecord::SIZE <= 4096);
const _: () = assert!(core::mem::offset_of!(ExecutionBridgeRecord, rip) == 0);
const _: () = assert!(
    core::mem::offset_of!(ExecutionBridgeRecord, gpr) + 56
        == core::mem::offset_of!(ExecutionBridgeRecord, call)
);
const _: () = assert!(core::mem::size_of::<ExecutionStateView>() == 32);
const _: () = assert!(core::mem::size_of::<ExecutionRegisters>() <= 4096);
const _: () = assert!(core::mem::size_of::<ExecutionSegments>() == 32);
const _: () = assert!(core::mem::offset_of!(ExecutionSegments, selectors) == 16);
const _: () = assert!(asl_abi_shim::EXECUTION_ISA_X64 == 1);
const _: () = assert!(asl_abi_shim::EXECUTION_ISA_X86 == 2);
const _: () = assert!(Frame::isa_index(Isa::A64) == 0);
const _: () = assert!(Frame::isa_index(Isa::X64) == 1);
const _: () = assert!(Frame::isa_index(Isa::X86) == 2);
const _: () = assert!(core::mem::size_of::<ExecutionFloatingPoint>() <= 4096);
const _: () = assert!(core::mem::size_of::<ExecutionCall>() == 288);
const _: () = assert!(core::mem::size_of::<ExecutionBridge>() == 32);
const _: () = assert!(core::mem::offset_of!(ExecutionBridge, pc) == 0);
const _: () = assert!(core::mem::offset_of!(ExecutionBridge, seq) == 8);
const _: () = assert!(core::mem::offset_of!(ExecutionBridge, target) == 16);
const _: () = assert!(core::mem::offset_of!(ExecutionBridge, continuation) == 24);
// ExecutionCall 的首字段是 state.registers：interwork 以它判断外层调用是否仍在 Frame。
const _: () = assert!(core::mem::offset_of!(ExecutionCall, state) == 0);
const _: () = assert!(
    core::mem::offset_of!(ExecutionCall, callee_gpr) + 80 + 8
        == core::mem::offset_of!(ExecutionCall, platform)
);
const _: () = assert!(
    core::mem::offset_of!(ExecutionCall, return_address) + 8
        == core::mem::offset_of!(ExecutionCall, bridge_cache)
);
const _: () = assert!(
    core::mem::offset_of!(ExecutionCall, resume.pc) + 8
        == core::mem::offset_of!(ExecutionCall, resume.sp)
);
const _: () = assert!(
    core::mem::offset_of!(ExecutionCall, resume.fpcr) + 8
        == core::mem::offset_of!(ExecutionCall, resume.fpsr)
);
const _: () = assert!(Frame::register_offset(18) == 144);
const _: () = assert!(Frame::register_offset(27) == 216);
const _: () = assert!(Frame::register_offset(28) == 224);
const _: () = assert!(Frame::X87_IP + 8 == Frame::X87_DP);

unsafe extern "C" {
    fn shim_enter(
        frame: *mut Frame,
        code: u64,
        control: *const NativeControl,
        need_isb: u64,
    ) -> u64;
    fn shim_enter_dit(
        frame: *mut Frame,
        code: u64,
        control: *const NativeControl,
        need_isb: u64,
    ) -> u64;
    fn shim_entry_abortable();
    fn shim_entry_end();
    fn shim_restore_host();
    fn shim_restore_host_dit();
    pub(super) fn shim_source_compare(source: *const u8, expected: *const u8, length: usize)
    -> i32;
    pub(super) fn shim_source_probe(source: *const u8) -> i32;
    fn shim_source_copy(destination: *mut u8, source: *const u8, length: usize) -> u64;
    fn shim_guest_write(destination: *mut u8, source: *const u8, length: usize) -> u64;
    fn shim_source_load16();
    fn shim_source_load8();
    fn shim_source_load4();
    fn shim_source_load1();
    fn shim_source_copy16();
    fn shim_source_copy1();
    fn shim_guest_write16();
    fn shim_guest_write1();
    fn shim_copy_fault();
    fn shim_source_probe4();
    fn shim_source_unreadable();
}

/// Signal actions must be installed and synchronous SEGV/BUS deliverable on this
/// thread. Only actual source loads can fault; the expected slice stays valid.
#[inline]
pub(super) unsafe fn source_matches(source: u64, expected: &[u8]) -> bool {
    unsafe { shim_source_compare(source as *const u8, expected.as_ptr(), expected.len()) == 0 }
}

/// Same signal and lifetime contract as source_matches; fills all of destination.
#[inline]
pub(super) unsafe fn source_copy(destination: &mut [u8], source: u64) -> Result<(), u64> {
    // SAFETY: The caller holds the guest window and synchronous fault handler.
    let fault = unsafe {
        shim_source_copy(
            destination.as_mut_ptr(),
            source as *const u8,
            destination.len(),
        )
    };
    if fault == 0 { Ok(()) } else { Err(fault) }
}

/// Same signal and lifetime contract as source_matches; writes every byte of
/// destination on `Ok(())`, and leaves a prefix partially written on `Err`.
#[inline]
pub(super) unsafe fn source_copy_uninit(
    destination: &mut [core::mem::MaybeUninit<u8>],
    source: u64,
) -> Result<(), u64> {
    // SAFETY: The caller holds the guest window and synchronous fault handler;
    // shim_source_copy only writes to destination and never reads it.
    let fault = unsafe {
        shim_source_copy(
            destination.as_mut_ptr().cast::<u8>(),
            source as *const u8,
            destination.len(),
        )
    };
    if fault == 0 { Ok(()) } else { Err(fault) }
}

/// Same signal and lifetime contract as source_matches; destination is the
/// actual guest projection and receives all of source unless a store faults.
#[inline]
pub(super) unsafe fn guest_write(destination: u64, source: &[u8]) -> Result<(), u64> {
    // SAFETY: The caller holds the guest window and synchronous fault handler.
    let fault = unsafe { shim_guest_write(destination as *mut u8, source.as_ptr(), source.len()) };
    if fault == 0 { Ok(()) } else { Err(fault) }
}

/// Same signal and lifetime contract as source_matches; reads exactly four bytes.
#[inline]
pub(super) unsafe fn source_readable(source: u64) -> bool {
    unsafe { shim_source_probe(source as *const u8) == 0 }
}

pub(super) enum AccessFixup {
    Resume(u64),
    CopyFault(u64),
}

/// 同步 SEGV/BUS 的修正去处。批量复制把准确访存地址交还调用方。
pub(super) fn source_read_fixup(pc: u64) -> Option<AccessFixup> {
    unsafe extern "C" {
        fn shim_bridge_call_guarded();
        fn shim_bridge_call_guarded_end();
        fn shim_bridge_call_slow();
        fn shim_bridge_return_guarded();
        fn shim_bridge_return_guarded_end();
        fn shim_bridge_return_slow();
        fn shim_interwork_enter_guarded();
        fn shim_interwork_enter_guarded_end();
        fn shim_interwork_enter_slow();
        fn shim_interwork_leave_guarded();
        fn shim_interwork_leave_guarded_end();
        fn shim_interwork_leave_slow();
        fn shim_interwork_callback_call_guarded();
        fn shim_interwork_callback_call_guarded_end();
        fn shim_interwork_callback_call_slow();
        fn shim_interwork_callback_return_guarded();
        fn shim_interwork_callback_return_guarded_end();
        fn shim_interwork_callback_return_slow();
    }
    for (start, end, resume) in [
        (
            shim_bridge_call_guarded as *const () as u64,
            shim_bridge_call_guarded_end as *const () as u64,
            shim_bridge_call_slow as *const () as u64,
        ),
        (
            shim_bridge_return_guarded as *const () as u64,
            shim_bridge_return_guarded_end as *const () as u64,
            shim_bridge_return_slow as *const () as u64,
        ),
        (
            shim_interwork_enter_guarded as *const () as u64,
            shim_interwork_enter_guarded_end as *const () as u64,
            shim_interwork_enter_slow as *const () as u64,
        ),
        (
            shim_interwork_leave_guarded as *const () as u64,
            shim_interwork_leave_guarded_end as *const () as u64,
            shim_interwork_leave_slow as *const () as u64,
        ),
        (
            shim_interwork_callback_call_guarded as *const () as u64,
            shim_interwork_callback_call_guarded_end as *const () as u64,
            shim_interwork_callback_call_slow as *const () as u64,
        ),
        (
            shim_interwork_callback_return_guarded as *const () as u64,
            shim_interwork_callback_return_guarded_end as *const () as u64,
            shim_interwork_callback_return_slow as *const () as u64,
        ),
    ] {
        if (start..end).contains(&pc) {
            return Some(AccessFixup::Resume(resume));
        }
    }
    // 批量复制的装载/存储散布在循环体内，按整个循环区间识别故障。
    for (start, end) in [
        (
            shim_source_copy16 as *const () as u64,
            shim_source_copy1 as *const () as u64,
        ),
        (
            shim_guest_write16 as *const () as u64,
            shim_guest_write1 as *const () as u64,
        ),
    ] {
        if (start..=end).contains(&pc) {
            return Some(AccessFixup::CopyFault(shim_copy_fault as *const () as u64));
        }
    }
    [
        shim_source_load16 as *const () as u64,
        shim_source_load8 as *const () as u64,
        shim_source_load4 as *const () as u64,
        shim_source_load1 as *const () as u64,
        shim_source_probe4 as *const () as u64,
    ]
    .contains(&pc)
    .then_some(AccessFixup::Resume(
        shim_source_unreadable as *const () as u64,
    ))
}

/// bridge 提交新 ISA 后、跳入目标前的待处理检查窗口：控制通知在这里改为
/// Fallthrough 离场，现场已完全在新 ISA 的寄存器中。
pub(super) fn bridge_abort(pc: u64) -> Option<u64> {
    unsafe extern "C" {
        fn shim_bridge_call_window();
        fn shim_bridge_call_window_end();
        fn shim_bridge_call_abort();
        fn shim_bridge_return_window();
        fn shim_bridge_return_window_end();
        fn shim_bridge_return_abort();
        fn shim_interwork_enter_window();
        fn shim_interwork_enter_window_end();
        fn shim_interwork_enter_abort();
        fn shim_interwork_leave_window();
        fn shim_interwork_leave_window_end();
        fn shim_interwork_leave_abort();
        fn shim_interwork_callback_call_window();
        fn shim_interwork_callback_call_window_end();
        fn shim_interwork_callback_call_abort();
        fn shim_interwork_callback_return_window();
        fn shim_interwork_callback_return_window_end();
        fn shim_interwork_callback_return_abort();
        fn shim_helper_window();
        fn shim_helper_window_end();
        fn shim_helper_abort();
    }
    [
        (
            shim_bridge_call_window as *const () as u64,
            shim_bridge_call_window_end as *const () as u64,
            shim_bridge_call_abort as *const () as u64,
        ),
        (
            shim_bridge_return_window as *const () as u64,
            shim_bridge_return_window_end as *const () as u64,
            shim_bridge_return_abort as *const () as u64,
        ),
        (
            shim_interwork_enter_window as *const () as u64,
            shim_interwork_enter_window_end as *const () as u64,
            shim_interwork_enter_abort as *const () as u64,
        ),
        (
            shim_interwork_leave_window as *const () as u64,
            shim_interwork_leave_window_end as *const () as u64,
            shim_interwork_leave_abort as *const () as u64,
        ),
        (
            shim_interwork_callback_call_window as *const () as u64,
            shim_interwork_callback_call_window_end as *const () as u64,
            shim_interwork_callback_call_abort as *const () as u64,
        ),
        (
            shim_interwork_callback_return_window as *const () as u64,
            shim_interwork_callback_return_window_end as *const () as u64,
            shim_interwork_callback_return_abort as *const () as u64,
        ),
        (
            shim_helper_window as *const () as u64,
            shim_helper_window_end as *const () as u64,
            shim_helper_abort as *const () as u64,
        ),
    ]
    .into_iter()
    .find_map(|(start, end, abort)| (start..end).contains(&pc).then_some(abort))
}

pub(super) fn entry_abortable(pc: u64) -> bool {
    (shim_entry_abortable as *const () as u64..shim_entry_end as *const () as u64).contains(&pc)
}

#[cfg(test)]
pub(super) fn transition_ranges() -> [(&'static str, u64, u64); 2] {
    unsafe extern "C" {
        fn shim_leave();
        fn shim_restore_saved_host_end();
    }
    [
        (
            "enter",
            shim_enter as *const () as u64,
            shim_entry_end as *const () as u64,
        ),
        (
            "leave",
            shim_leave as *const () as u64,
            shim_restore_saved_host_end as *const () as u64,
        ),
    ]
}

#[cfg(test)]
pub(super) fn dit_transition_ranges() -> [(&'static str, u64, u64); 2] {
    unsafe extern "C" {
        fn shim_leave_dit();
        fn shim_asm_end();
    }
    [
        (
            "dit_prefix",
            shim_enter_dit as *const () as u64,
            shim_leave_dit as *const () as u64,
        ),
        (
            "dit_leave",
            shim_leave_dit as *const () as u64,
            shim_asm_end as *const () as u64,
        ),
    ]
}

pub(super) fn fault_return_address(dit: bool) -> u64 {
    if dit {
        shim_restore_host_dit as *const () as u64
    } else {
        shim_restore_host as *const () as u64
    }
}

pub(super) fn interwork_bridge_return() -> u64 {
    unsafe extern "C" {
        fn shim_interwork_bridge_return();
    }
    shim_interwork_bridge_return as *const () as u64
}

pub(super) fn helpers() -> [u64; 2] {
    unsafe extern "C" {
        fn shim_helper_trampoline();
    }
    [
        shim_helper_trampoline as *const () as u64,
        crate::helpers::HELPER_TABLE.as_ptr() as u64,
    ]
}

/// 最终 Frame 为 A64 时返回当前托管 PSTATE；dit=true 还托管真实 DIT，x64 Frame
/// 入场时 DIT 取 RFLAGS 第 24 位（恒 0），返回值不含 guest 状态。调用方保证该模式
/// 已经过发布时的实际宿主能力校验。
/// 故障恢复入口跳过 guest 保存，
/// 其返回位模式不得当作 guest 状态；调用方须先检查故障结果。
#[inline]
pub(super) unsafe fn enter(
    frame: *mut Frame,
    code: u64,
    dit: bool,
    control: *const NativeControl,
    need_isb: bool,
) -> u64 {
    let need_isb = u64::from(need_isb);
    unsafe {
        if dit {
            shim_enter_dit(frame, code, control, need_isb)
        } else {
            shim_enter(frame, code, control, need_isb)
        }
    }
}

pub(super) unsafe fn publish(write: *mut u8, execute: *mut u8, length: usize) {
    let ctr: u64;
    unsafe {
        core::arch::asm!("mrs {ctr}, ctr_el0", ctr = out(reg) ctr, options(nomem, nostack, preserves_flags));
    }
    let data_line = 4usize << ((ctr >> 16) & 15);
    let instruction_line = 4usize << (ctr & 15);
    let first = write as usize;
    let end = first + length;
    for line in ((first & !(data_line - 1))..end).step_by(data_line) {
        unsafe {
            core::arch::asm!("dc cvau, {line}", line = in(reg) line, options(nostack, preserves_flags));
        }
    }
    unsafe {
        core::arch::asm!("dsb ish", options(nostack, preserves_flags));
    }
    let first = execute as usize;
    let end = first + length;
    for line in ((first & !(instruction_line - 1))..end).step_by(instruction_line) {
        unsafe {
            core::arch::asm!("ic ivau, {line}", line = in(reg) line, options(nostack, preserves_flags));
        }
    }
    unsafe {
        core::arch::asm!("dsb ish", "isb", options(nostack, preserves_flags));
    }
}

/// 清理包含 `write_va` 的数据缓存行到 PoU，供批量原地改写分支指令的阶段 1 使用。
///
/// # Safety
/// `write_va` 必须指向当前进程可读写的有效映射地址。
#[inline]
pub(super) unsafe fn clean_dcache_line(write_va: u64) {
    // SAFETY: 调用方保证 `write_va` 为有效映射地址；不设 `nomem` 以禁止前序原子写跨过缓存维护重排。
    unsafe {
        core::arch::asm!("dc cvau, {line}", line = in(reg) write_va, options(nostack, preserves_flags));
    }
}

/// 等待本批 `DC CVAU` 在 Inner Shareable 域内全部到达 PoU。
///
/// # Safety
/// 无额外内存前提，但仅应在配套 `DC CVAU` 之后、`IC IVAU` 之前调用。
#[inline]
pub(super) unsafe fn dsb_ish() {
    // SAFETY: 架构级内存屏障，不访问栈或标志位。
    unsafe {
        core::arch::asm!("dsb ish", options(nostack, preserves_flags));
    }
}

/// 按执行视图虚拟地址 `execute_va` 失效对应指令缓存行（覆盖 VIPT L1I 别名）。
///
/// # Safety
/// `execute_va` 必须指向与写入页同一底层对象的有效可执行映射地址，且前序 `DC CVAU` 已由 `dsb_ish` 完成。
#[inline]
pub(super) unsafe fn invalidate_icache_line(execute_va: u64) {
    // SAFETY: 调用方保证 `execute_va` 为有效执行映射地址且数据已到达 PoU。
    unsafe {
        core::arch::asm!("ic ivau, {line}", line = in(reg) execute_va, options(nostack, preserves_flags));
    }
}

/// 等待本批 `IC IVAU` 在 Inner Shareable 域完成并刷新当前核取指流水线。
///
/// # Safety
/// 无额外内存前提，应在整批 `IC IVAU` 完成后调用一次。
#[inline]
pub(super) unsafe fn finish_icache_sync() {
    // SAFETY: 架构级同步屏障，不访问栈或标志位。
    unsafe {
        core::arch::asm!("dsb ish", "isb", options(nostack, preserves_flags));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_trampoline_registers_signal_abort_window_and_table() {
        unsafe extern "C" {
            fn shim_helper_window();
            fn shim_helper_window_end();
            fn shim_helper_abort();
        }
        let start = shim_helper_window as *const () as u64;
        let end = shim_helper_window_end as *const () as u64;
        let abort = shim_helper_abort as *const () as u64;
        assert!(end > start);
        for pc in (start..end).step_by(4) {
            assert_eq!(bridge_abort(pc), Some(abort), "pc={pc:#x}");
        }
        assert_eq!(bridge_abort(end), None);
        let [trampoline, table] = helpers();
        assert_ne!(trampoline, 0);
        assert_eq!(table, crate::helpers::HELPER_TABLE.as_ptr() as u64);
    }
}
