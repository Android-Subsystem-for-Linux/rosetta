#![no_std]

use core::ffi::c_void;

pub use xta64_wine::ffi;

core::arch::global_asm!(include_str!("../asm/load_config_arm64ec.S"));
core::arch::global_asm!(include_str!("../asm/arm64ec_entry.S"));

const STATUS_NOT_IMPLEMENTED: i32 = -1073741822; // 0xC0000002

#[unsafe(no_mangle)]
pub extern "system" fn ProcessInit() -> i32 {
    // 引用 ntdll 导入确保导入表审计验证 ntdll.dll 链接路径。
    let _ = ffi::NtContinue as *const () as usize;
    STATUS_NOT_IMPLEMENTED
}

#[unsafe(no_mangle)]
pub extern "system" fn ProcessTerm(_handle: *mut c_void, _after: u8, _status: i32) {}

#[unsafe(no_mangle)]
pub extern "system" fn ThreadInit() -> i32 {
    STATUS_NOT_IMPLEMENTED
}

#[unsafe(no_mangle)]
pub extern "system" fn ThreadTerm(_handle: *mut c_void, _exit_code: i32) {}

#[unsafe(no_mangle)]
pub extern "system" fn BeginSimulation() {
    // SAFETY: 骨架占位入口，Commit 3 实现完整仿真切换。
    unsafe {
        core::arch::asm!("brk #1", options(noreturn, nostack));
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn ResetToConsistentState(
    _rec: *mut c_void,
    _guest_ctx: *mut c_void,
    _native_ctx: *mut c_void,
) {
}

#[unsafe(no_mangle)]
pub extern "system" fn UpdateProcessorInformation(_info: *mut c_void) {}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpu64IsProcessorFeaturePresent(_feature: u32) -> u8 {
    0
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpu64FlushInstructionCache(_addr: *const c_void, _size: usize) {}

#[unsafe(no_mangle)]
pub extern "system" fn FlushInstructionCacheHeavy(_addr: *const c_void, _size: usize) {}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpu64NotifyMemoryDirty(_addr: *mut c_void, _size: usize) {}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpu64NotifyReadFile(
    _handle: *mut c_void,
    _addr: *mut c_void,
    _size: usize,
    _after: u8,
    _status: i32,
) {
}

#[unsafe(no_mangle)]
pub extern "system" fn NotifyMapViewOfSection(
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
pub extern "system" fn NotifyMemoryAlloc(
    _base: *mut c_void,
    _size: usize,
    _alloc_type: u32,
    _protect: u32,
    _after: u8,
    _status: i32,
) {
}

#[unsafe(no_mangle)]
pub extern "system" fn NotifyMemoryFree(
    _base: *mut c_void,
    _size: usize,
    _free_type: u32,
    _after: u8,
    _status: i32,
) {
}

#[unsafe(no_mangle)]
pub extern "system" fn NotifyMemoryProtect(
    _base: *mut c_void,
    _size: usize,
    _new_protect: u32,
    _after: u8,
    _status: i32,
) {
}

#[unsafe(no_mangle)]
pub extern "system" fn NotifyUnmapViewOfSection(_base: *mut c_void, _after: u8, _status: i32) {}
