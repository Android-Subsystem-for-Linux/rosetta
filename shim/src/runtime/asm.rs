//! 宿主 ABI 与固定寄存器契约；偏移从 Rust 布局生成。
use crate::state::{Frame, NativeControl};

pub(super) const INTERRUPTED: u64 = u64::MAX;
const _: () = assert!(super::abi::SYSMSG__THREAD_STATE_NONE == 0);

core::arch::global_asm!(concat!(include_str!("asm/macros.S"), include_str!("asm/entry.S")),
host_sp = const Frame::HOST_SP, entry = const Frame::ENTRY, fpcr = const Frame::FPCR, fpsr = const Frame::FPSR, flags = const Frame::FLAGS, q = const Frame::Q, isa = const Frame::ISA, deferred = const Frame::DEFERRED, window_base = const Frame::WINDOW_BASE,
sp = const Frame::SP, control = const Frame::CONTROL, pending = const Frame::PENDING,
control_message = const NativeControl::MESSAGE, message_prep = const super::abi::SYSMSG__THREAD_STATE_PREP,
gate = const Frame::GATE, gate_native = sym super::gate::Gate::native, dit_mask = const Frame::DIT_MASK,
);
core::arch::global_asm!(include_str!("asm/source.S"));

unsafe extern "C" {
    fn shim_enter(frame: *mut Frame, code: u64, control: *const NativeControl) -> u64;
    fn shim_enter_dit(frame: *mut Frame, code: u64, control: *const NativeControl) -> u64;
    fn shim_entry_abortable();
    fn shim_entry_end();
    fn shim_restore_host();
    fn shim_restore_host_dit();
    pub(super) fn shim_source_compare(source: *const u8, expected: *const u8, length: usize)
    -> i32;
    pub(super) fn shim_source_probe(source: *const u8) -> i32;
    fn shim_source_copy(destination: *mut u8, source: *const u8, length: usize) -> i32;
    fn shim_guest_write(destination: *mut u8, source: *const u8, length: usize) -> i32;
    fn shim_source_load16();
    fn shim_source_load8();
    fn shim_source_load4();
    fn shim_source_load1();
    fn shim_source_copy16();
    fn shim_source_copy1();
    fn shim_guest_write16();
    fn shim_guest_write1();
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
pub(super) unsafe fn source_copy(destination: &mut [u8], source: u64) -> bool {
    unsafe {
        shim_source_copy(
            destination.as_mut_ptr(),
            source as *const u8,
            destination.len(),
        ) == 0
    }
}

/// Same signal and lifetime contract as source_matches; destination is the
/// actual guest projection and receives all of source unless a store faults.
#[inline]
pub(super) unsafe fn guest_write(destination: u64, source: &[u8]) -> bool {
    unsafe { shim_guest_write(destination as *mut u8, source.as_ptr(), source.len()) == 0 }
}

/// Same signal and lifetime contract as source_matches; reads exactly four bytes.
#[inline]
pub(super) unsafe fn source_readable(source: u64) -> bool {
    unsafe { shim_source_probe(source as *const u8) == 0 }
}

pub(super) fn source_read_fixup(pc: u64) -> Option<u64> {
    [
        shim_source_load16 as *const () as u64,
        shim_source_load8 as *const () as u64,
        shim_source_load4 as *const () as u64,
        shim_source_load1 as *const () as u64,
        shim_source_copy16 as *const () as u64,
        shim_source_copy1 as *const () as u64,
        shim_guest_write16 as *const () as u64,
        shim_guest_write1 as *const () as u64,
        shim_source_probe4 as *const () as u64,
    ]
    .contains(&pc)
    .then_some(shim_source_unreadable as *const () as u64)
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
) -> u64 {
    unsafe {
        if dit {
            shim_enter_dit(frame, code, control)
        } else {
            shim_enter(frame, code, control)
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
