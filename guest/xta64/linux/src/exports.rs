//! Rust 提供给 Box64 C 代码的符号。cbindgen 从这里生成签名核对头，Box64 的
//! `box64cpu.h`、`bridge.h` 声明与这里的定义在编译期对比。

#![allow(non_snake_case)]
// 类型名必须与 Box64 的 C 标签一致，cbindgen 生成的头才能与它的声明对接。
#![allow(non_camel_case_types)]

use crate::{bridges, callback, cpuinfo, run};

/// Box64 的 `x64emu_t`（C 标签 `x64emu_s`）。布局由 bindgen 生成，这里只作为
/// C 侧的公开句柄；字段访问一律经 [`crate::ffi`] 的绑定类型。
pub struct x64emu_s {
    _private: [u8; 0],
}

/// Box64 的 `bridge_t`（C 标签 `bridge_s`）。
pub struct bridge_s {
    _private: [u8; 0],
}

/// Box64 唯一的执行入口；实现见 [`run`]。
///
/// # Safety
///
/// 由 Box64 以有效的 x64emu_t 调用；x64emu_t 在调用期间保持有效。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Run(emu: *mut x64emu_s, step: i32) -> i32 {
    // SAFETY: 契约由调用方保证。
    unsafe { run::run(emu.cast(), step) }
}

/// Box64 反向回调入口；64 位快路径直经 `/dev/xta64` `EXECUTION_CALL`，实现见 [`callback`]。
///
/// # Safety
///
/// 由 Box64 以有效的 x64emu_t 调用；x64emu_t 在调用期间保持有效。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn DynaCall(emu: *mut x64emu_s, addr: usize, no_alt: i32) {
    // SAFETY: 契约由调用方保证。
    unsafe { callback::dyna_call(emu.cast(), addr, no_alt) }
}

/// Box64 的 `custommmap.c` 读取它判断是否进入过 32 位代码段，由 [`run`] 在进入 32 位执行前单调置 1。
#[unsafe(no_mangle)]
pub static mut running32bits: i32 = 0;

/// 卸载库时清空直接调用缓存，再调用 Box64 原来的 `FreeBridge`。
///
/// # Safety
///
/// 由 Box64 以有效的 `bridge_t**` 句柄调用；调用方保证待释放的 bridge 表不再被执行。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn FreeBridge(bridge: *mut *mut bridge_s) {
    // SAFETY: Box64 用有效 bridge 句柄调用；缓存清空与本模块的静态存储一致。
    unsafe { bridges::free_bridge(bridge.cast()) }
}

/// 经 `-Wl,--wrap=CreateCPUInfoFile` 接管 Box64 `wrappedlibc.c` 的 `/proc/cpuinfo` 合成，
/// 保证报告的 CPU 标志与 `shim` `CPUID` 严格 1:1 一致。
#[unsafe(no_mangle)]
pub extern "C" fn __wrap_CreateCPUInfoFile(fd: i32) {
    cpuinfo::write_to_fd(fd);
}
