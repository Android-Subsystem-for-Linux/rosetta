//! 设备/直接探针集合:全部探针代码独立于生产 a64shim。
//! 生产库经 `probe` feature 暴露探针所需的内部面;默认生产构建不含任何探针。

/// 探针日志:与生产 cbinding::ndk_log 同一 NDK 函数的手写声明。
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
pub mod ndk_log {
    use core::ffi::{c_char, c_int};

    unsafe extern "C" {
        pub fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
    }
}

#[cfg(all(target_arch = "aarch64", target_os = "android"))]
pub mod branch_offset_probe;
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
pub mod call_return_probe;
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
pub mod direct_call_probe;
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
pub mod entry_public_probe;
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
pub mod interrupt_safe_probe;
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
pub mod invalid_code_probe;
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
pub mod transform_dump_probe;
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
pub mod vector_minimal_probe;

#[cfg(all(target_arch = "aarch64", target_os = "android"))]
pub use branch_offset_probe::run_branch_offset_probe;
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
pub use call_return_probe::run_call_return_probe;
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
pub use direct_call_probe::run_direct_call_probe;
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
pub use entry_public_probe::run_public_entry_probe;
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
pub use interrupt_safe_probe::{run_interrupt_safe_probe, run_poll_bench};
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
pub use invalid_code_probe::run_invalid_code_probe;
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
pub use transform_dump_probe::{
    run as run_transform_dump_probe, run_block as run_transform_dump_block_probe,
    run_exec as run_transform_dump_exec_probe, run_f128_repro,
};
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
pub use vector_minimal_probe::run_vector_minimal_probe;

/// 探针进程显式预留客体窗口;.init_array 构造器已先行时本调用幂等。
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
pub fn reserve_for_probe() {
    a64shim::guest_memory::reserve();
}

/// 生产 FGS 窗口的产品级验证(探针 APK 的 Java 侧直调)。
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_github_rosetta_gumprobe_OffsetProbeService_runProductWindowNative(
    _env: *mut core::ffi::c_void,
    _klass: *mut core::ffi::c_void,
) {
    use crate::ndk_log;
    use a64shim::{guest_memory, sys::raw_syscall};
    use std::ffi::CString;

    const LOGICAL_PAGE: u64 = 2 << 30;
    let bounds = guest_memory::bounds();
    let host = guest_memory::host_address(LOGICAL_PAGE, 4096);
    let base = guest_memory::host_bounds()
        .map(|(base, _)| base)
        .unwrap_or(0);
    let mut ok = false;
    if let (Some((0, limit)), Some(host)) = (bounds, host) {
        let name = b"rosetta-window-fgs-probe\0";
        let fd = raw_syscall(
            libc::SYS_memfd_create as u64,
            [name.as_ptr() as u64, libc::MFD_CLOEXEC as u64, 0, 0, 0, 0],
        );
        if fd >= 0 {
            if unsafe { libc::ftruncate(fd as i32, 4096) } == 0 {
                let mapped = raw_syscall(
                    libc::SYS_mmap as u64,
                    [
                        host,
                        4096,
                        (libc::PROT_READ | libc::PROT_WRITE) as u64,
                        (libc::MAP_SHARED | libc::MAP_FIXED) as u64,
                        fd as u64,
                        0,
                    ],
                );
                if mapped == host as i64 {
                    unsafe { core::ptr::write_volatile(host as *mut u64, 0x1234_5678) };
                    ok = unsafe { core::ptr::read_volatile(host as *const u64) } == 0x1234_5678
                        && guest_memory::unmap_guest(LOGICAL_PAGE, 4096) == 0;
                }
            }
            let _ = raw_syscall(libc::SYS_close as u64, [fd as u64, 0, 0, 0, 0, 0]);
        }
        let message = format!(
            "PRODUCT_WINDOW_{} base={base:#x} logical_limit={limit:#x}",
            if ok { "PASS" } else { "FAIL" }
        );
        let c = CString::new(message).unwrap();
        unsafe { ndk_log::__android_log_write(4, c"RosettaGumNative".as_ptr(), c.as_ptr()) };
    } else {
        unsafe {
            ndk_log::__android_log_write(
                6,
                c"RosettaGumNative".as_ptr(),
                c"PRODUCT_WINDOW_FAIL reservation".as_ptr(),
            )
        };
    }
    unsafe { libc::_exit(if ok { 0 } else { 2 }) };
}
