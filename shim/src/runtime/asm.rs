//! 宿主 ABI 与固定寄存器契约；偏移从 Rust 布局生成。
use super::native::{NativeCache, NativeEntry, NativeSegment};
use crate::state::{Frame, NativeControl};

// 正常 A64 仅返回 NZCV/DIT，x64 返回零；此值只表示原生入场被取消。
pub(super) const INTERRUPTED: u64 = u64::MAX;
const _: () = assert!(super::abi::SYSMSG__THREAD_STATE_NONE == 0);
// Dispatcher LDP loads these adjacent fields as one pair.
const _: () = assert!(NativeSegment::EXPECTED == NativeSegment::START + 8);

core::arch::global_asm!(concat!(include_str!("asm/macros.S"), include_str!("asm/entry.S")),
host_sp = const Frame::HOST_SP, entry = const Frame::ENTRY, fpcr = const Frame::FPCR, fpsr = const Frame::FPSR, flags = const Frame::FLAGS, q = const Frame::Q, isa = const Frame::ISA, deferred = const Frame::DEFERRED, window_base = const Frame::WINDOW_BASE,
sp = const Frame::SP, control = const Frame::CONTROL,
control_pending = const NativeControl::PENDING, control_message = const NativeControl::MESSAGE, message_prep = const super::abi::SYSMSG__THREAD_STATE_PREP,
);
// One input text section keeps the private compare call in range without a
// linker veneer that could overwrite its x16/x17 descriptor/cursor contract.
core::arch::global_asm!(concat!(include_str!("asm/source.S"), include_str!("asm/dispatch.S")),
frame_pc = const Frame::PC, frame_entry = const Frame::ENTRY,
control_cache = const NativeControl::CACHE, control_current = const NativeControl::CURRENT,
control_seen = const NativeControl::SEEN, control_stamps = const NativeControl::STAMPS,
control_slots = const NativeControl::SLOTS,
control_session = const NativeControl::SESSION, control_scratch = const NativeControl::SCRATCH,
cache_slot_bits = const NativeCache::SLOT_BITS,
cache_epoch = const NativeCache::EPOCH, native_pc = const NativeEntry::PC,
native_chain_pc = const NativeEntry::CHAIN_PC, native_segments = const NativeEntry::SEGMENTS,
native_count = const NativeEntry::COUNT, segment_size = const NativeSegment::SIZE,
segment_start = const NativeSegment::START, segment_length = const NativeSegment::LENGTH,
executable_native = const super::Executable::NATIVE_OFFSET,
);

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
    fn shim_source_load16();
    fn shim_source_load8();
    fn shim_source_load4();
    fn shim_source_load1();
    fn shim_source_probe4();
    fn shim_source_unreadable();
    fn shim_native_dispatch();
}

pub(super) fn dispatch_address() -> u64 {
    shim_native_dispatch as *const () as u64
}

/// Signal actions must be installed and synchronous SEGV/BUS deliverable on this
/// thread. Only actual source loads can fault; the expected slice stays valid.
#[inline]
pub(super) unsafe fn source_matches(source: u64, expected: &[u8]) -> bool {
    unsafe { shim_source_compare(source as *const u8, expected.as_ptr(), expected.len()) == 0 }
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

/// x64原生调用的交接边界；恢复可能已前滚过尚未执行的读后围栏。
#[inline]
pub(super) fn memory_barrier() {
    // SAFETY: DMB在A64 EL0可用，不访问指针或修改SP/NZCV；保留编译器内存clobber。
    unsafe {
        core::arch::asm!("dmb ish", options(nostack, preserves_flags));
    }
}

/// 只在正常 A64 离场时返回当前托管 PSTATE；dit=true 还托管真实 DIT。
/// 调用方保证该模式已经过发布时的实际宿主能力校验，x64 不启用 DIT。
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
