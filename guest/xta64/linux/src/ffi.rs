//! Box64 的 C 类型与符号。生成文件来自 Box64 的真实头文件与翻译单元；这里只补
//! C 宏在 Rust 中的等价访问器，不复制结构布局。

// 生成文件展开 bindgen 按 allowlist 产出的完整依赖闭包；allow 只覆盖生成模块，
// 不掩盖本文件手写访问器的诊断。
#[allow(
    dead_code,
    non_upper_case_globals,
    non_camel_case_types,
    non_snake_case,
    clippy::all,
    clippy::pedantic,
    clippy::nursery
)]
pub mod box64 {
    include!(concat!(env!("OUT_DIR"), "/box64_bindings.rs"));
    #[cfg(feature = "loader")]
    include!(concat!(env!("OUT_DIR"), "/simple_wrappers.rs"));
}

#[allow(
    dead_code,
    non_upper_case_globals,
    non_camel_case_types,
    non_snake_case,
    clippy::all,
    clippy::pedantic,
    clippy::nursery
)]
pub mod signals {
    include!(concat!(env!("OUT_DIR"), "/signals_bindings.rs"));
}

#[allow(
    dead_code,
    non_upper_case_globals,
    non_camel_case_types,
    non_snake_case,
    clippy::all,
    clippy::pedantic,
    clippy::nursery
)]
pub mod signal32 {
    include!(concat!(env!("OUT_DIR"), "/signal32_bindings.rs"));
}

#[allow(
    dead_code,
    non_upper_case_globals,
    non_camel_case_types,
    non_snake_case,
    clippy::all,
    clippy::pedantic,
    clippy::nursery
)]
pub mod bridge {
    include!(concat!(env!("OUT_DIR"), "/bridge_bindings.rs"));
}

#[allow(
    dead_code,
    non_upper_case_globals,
    non_camel_case_types,
    non_snake_case,
    clippy::all,
    clippy::pedantic,
    clippy::nursery
)]
pub mod dynarec {
    include!(concat!(env!("OUT_DIR"), "/dynarec_bindings.rs"));
}

use asl_abi_shim::ExecutionRegisters;
use box64::x64emu_s;

/// C 的 `printf_log(LOG_NONE, ...)` 经 `printf_log_prefix(1, LOG_NONE)` 展开后的 prefix。
pub const LOG_NONE_PREFIX: libc::c_int = 2;

// 公开寄存器视图直接指向 x64emu_t 的存储；Box64 用 #pragma pack 声明的向量类型
// 让 bindgen 的通用布局测试误判对齐，这里只断言真正依赖的字段偏移。
const _: () = {
    use core::mem::{align_of, offset_of, size_of};
    assert!(offset_of!(x64emu_s, regs) == offset_of!(ExecutionRegisters, gpr));
    assert!(offset_of!(x64emu_s, eflags) == offset_of!(ExecutionRegisters, flags));
    assert!(offset_of!(x64emu_s, ip) == offset_of!(ExecutionRegisters, pc));
    assert!(offset_of!(x64emu_s, xmm) == offset_of!(ExecutionRegisters, vectors));
    assert!(offset_of!(x64emu_s, ymm) == offset_of!(ExecutionRegisters, vectors) + 16 * 16);
    assert!(align_of::<x64emu_s>() == align_of::<ExecutionRegisters>());
    assert!(box64::_ES as usize == asl_abi_shim::EXECUTION_SEG_ES as usize);
    assert!(box64::_CS as usize == asl_abi_shim::EXECUTION_SEG_CS as usize);
    assert!(box64::_SS as usize == asl_abi_shim::EXECUTION_SEG_SS as usize);
    assert!(box64::_DS as usize == asl_abi_shim::EXECUTION_SEG_DS as usize);
    assert!(box64::_FS as usize == asl_abi_shim::EXECUTION_SEG_FS as usize);
    assert!(box64::_GS as usize == asl_abi_shim::EXECUTION_SEG_GS as usize);
    assert!(size_of::<box64::sig_atomic_t>() == size_of::<i32>());
};

/// `R_RIP`：Box64 把指令指针存在 `ip.q[0]`。
///
/// # Safety
///
/// `emu` 必须指向有效的 x64emu_t。
pub unsafe fn rip(emu: *mut x64emu_s) -> u64 {
    // SAFETY: 调用方保证 `emu` 指向有效的 x64emu_t；`ip` 是普通寄存器联合体。
    unsafe { (*emu).ip.q[0] }
}

/// # Safety
///
/// 同 [`rip`]。
pub unsafe fn set_rip(emu: *mut x64emu_s, value: u64) {
    // SAFETY: 同 `rip`。
    unsafe {
        (*emu).ip.q[0] = value;
    }
}

/// `ACCESS_FLAG(F_TF)`。
///
/// # Safety
///
/// `emu` 必须指向有效的 x64emu_t。
pub unsafe fn single_step(emu: *mut x64emu_s) -> bool {
    // SAFETY: 调用方保证 `emu` 有效；位域读取不产生引用。
    unsafe { (*emu).eflags.f._F_TF() != 0 }
}

/// `BOX64ENV(log)`。
///
/// # Safety
///
/// Box64 已完成环境初始化；只按值读取全局配置。
pub unsafe fn env_log() -> libc::c_int {
    // SAFETY: `box64env` 是 Box64 初始化的全局量；按值读取字段，不跨调用保留引用。
    unsafe { (*core::ptr::addr_of!(box64::box64env)).log }
}

/// `BOX64ENV(rolling_log)`。
///
/// # Safety
///
/// 同 [`env_log`]。
pub unsafe fn env_rolling_log() -> libc::c_int {
    // SAFETY: 同 `env_log`。
    unsafe { (*core::ptr::addr_of!(box64::box64env)).rolling_log }
}

/// `box64env.dynarec_fastnan`。
///
/// # Safety
///
/// 同 [`env_log`]。
pub unsafe fn env_fast_nan() -> libc::c_int {
    // SAFETY: 同 `env_log`。
    unsafe { (*core::ptr::addr_of!(box64::box64env)).dynarec_fastnan }
}

/// `box64env.dynarec_fastround`。
///
/// # Safety
///
/// 同 [`env_log`]。
pub unsafe fn env_fast_round() -> libc::c_int {
    // SAFETY: 同 `env_log`。
    unsafe { (*core::ptr::addr_of!(box64::box64env)).dynarec_fastround }
}

/// `box64env.avx`（默认由 `interop/core.h` 设为 2；`BOX64_AVX=0|1|2` 分别对应禁用 AVX、仅 AVX1、全量 AVX2）。
///
/// # Safety
///
/// 同 [`env_log`]。
pub unsafe fn env_avx() -> libc::c_int {
    // SAFETY: 同 `env_log`。
    unsafe { (*core::ptr::addr_of!(box64::box64env)).avx }
}

/// `box64env.dynarec_strongmem`（上游范围 `0..=4`，调用方钳位至 ABI `0..=3`）。
///
/// # Safety
///
/// 同 [`env_log`]。
pub unsafe fn env_dynarec_strongmem() -> libc::c_int {
    // SAFETY: 同 `env_log`。
    unsafe { (*core::ptr::addr_of!(box64::box64env)).dynarec_strongmem }
}

/// `box64_wine`。
///
/// # Safety
///
/// Box64 已完成环境初始化；只按值读取全局配置。
pub unsafe fn wine() -> libc::c_int {
    // SAFETY: 全局 int，只在 Box64 初始化时写入。
    unsafe { *core::ptr::addr_of!(box64::box64_wine) }
}

/// `box64_is32bits`。
///
/// # Safety
///
/// Box64 已完成初始化；只按值读取全局模式标志。
pub unsafe fn is_32bits_mode() -> bool {
    // SAFETY: 全局 int，只在 Box64 初始化时写入。
    unsafe { *core::ptr::addr_of!(box64::box64_is32bits) != 0 }
}

/// `box64_sysinfo` 原始只读指针。
///
/// # Safety
///
/// Box64 已完成系统信息初始化；调用方仅读取其中的标量与只读 C 字符串字段。
pub unsafe fn sysinfo_ptr() -> *const box64::sysinfo_t {
    core::ptr::addr_of!(box64::box64_sysinfo)
}

/// 当前指令流是否处于 32 位 x86 模式（与 Box64 `dynarec.c` 一致：`CS == 0x23`）。
///
/// # Safety
///
/// `emu` 必须指向有效的 `x64emu_t`。
pub unsafe fn is_32bits(emu: *const x64emu_s) -> bool {
    // SAFETY: 调用方保证 `emu` 有效；Box64 在创建 `x64emu_t` 时总是初始化 `segs[_CS]`。
    unsafe { (*emu).segs[box64::_CS as usize] == 0x23 }
}
