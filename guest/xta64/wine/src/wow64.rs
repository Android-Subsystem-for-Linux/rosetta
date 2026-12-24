#![no_std]

use core::ffi::c_void;

pub use xta64_wine::ffi;

core::arch::global_asm!(include_str!("../asm/chkstk_arm64.S"));

const STATUS_NOT_IMPLEMENTED: i32 = -1073741822; // 0xC0000002

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuProcessInit() -> i32 {
    let _ = ffi::NtAllocateVirtualMemory as *const () as usize;
    let _ = ffi::Wow64SystemServiceEx as *const () as usize;
    STATUS_NOT_IMPLEMENTED
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuProcessTerm(_handle: *mut c_void, _after: u8, _status: i32) {}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuThreadInit() -> i32 {
    STATUS_NOT_IMPLEMENTED
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuThreadTerm(_handle: *mut c_void, _exit_code: i32) {}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuSimulate() {
    // SAFETY: 骨架占位入口，Commit 3 实现完整仿真循环。
    unsafe {
        core::arch::asm!("brk #1", options(noreturn, nostack));
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuGetBopCode() -> *const c_void {
    core::ptr::null()
}

#[unsafe(no_mangle)]
pub extern "system" fn __wine_get_unix_opcode() -> *const c_void {
    core::ptr::null()
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuGetContext(
    _thread: *mut c_void,
    _process: *mut c_void,
    _unknown: *mut c_void,
    _ctx: *mut c_void,
) -> i32 {
    STATUS_NOT_IMPLEMENTED
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuSetContext(
    _thread: *mut c_void,
    _process: *mut c_void,
    _unknown: *mut c_void,
    _ctx: *const c_void,
) -> i32 {
    STATUS_NOT_IMPLEMENTED
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuResetToConsistentState(_ptrs: *mut c_void) -> i32 {
    0
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuIsProcessorFeaturePresent(_feature: u32) -> u8 {
    0
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuUpdateProcessorInformation(_info: *mut c_void) {}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuFlushInstructionCache2(_addr: *const c_void, _size: usize) {}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuFlushInstructionCacheHeavy(_addr: *const c_void, _size: usize) {}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuNotifyMapViewOfSection(
    _section: *mut c_void,
    _base: *mut c_void,
    _view_base: *mut c_void,
    _size: usize,
    _alloc_type: u32,
    _protect: u32,
) -> i32 {
    0
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuNotifyMemoryAlloc(
    _base: *mut c_void,
    _size: usize,
    _alloc_type: u32,
    _protect: u32,
    _after: u8,
    _status: i32,
) {
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuNotifyMemoryDirty(_addr: *mut c_void, _size: usize) {}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuNotifyMemoryFree(
    _base: *mut c_void,
    _size: usize,
    _free_type: u32,
    _after: u8,
    _status: i32,
) {
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuNotifyMemoryProtect(
    _base: *mut c_void,
    _size: usize,
    _new_protect: u32,
    _after: u8,
    _status: i32,
) {
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuNotifyProcessExecuteFlagsChange(_flags: u32) {}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuNotifyReadFile(
    _handle: *mut c_void,
    _addr: *mut c_void,
    _size: usize,
    _after: u8,
    _status: i32,
) {
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuNotifyUnmapViewOfSection(_base: *mut c_void, _after: u8, _status: i32) {
}
