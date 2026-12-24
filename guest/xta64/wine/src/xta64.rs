//! `/dev/xta64` Linux AArch64 原始 `svc #0` 接入与指令缓存失效。
//!
//! 仅在初始化/销毁期使用 4 条固定内核号（`openat`/`ioctl`/`mmap`/`close`/`munmap`），
//! 零 Wine unixlib 耦合、零伴生 `.so`；热路径零 `svc #0`。

#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec"))]
use asl_abi_shim::{EXECUTION_IMAGE_SIZE, ExecutionConfig, SHIM_PREPARE_EXECUTION};
use core::ffi::c_void;

#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec"))]
const SYS_IOCTL: usize = 29;
#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec"))]
const SYS_OPENAT: usize = 56;
#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec"))]
const SYS_CLOSE: usize = 57;
#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec"))]
const SYS_MUNMAP: usize = 215;
#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec"))]
const SYS_MMAP: usize = 222;

#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec"))]
const AT_FDCWD: usize = (-100isize) as usize;
#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec"))]
const O_RDONLY_CLOEXEC: usize = 0x80000;
#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec"))]
const PROT_READ_EXEC: usize = 5;
#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec"))]
const MAP_SHARED: usize = 1;

#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec"))]
const DEVICE_PATH: &[u8] = b"/dev/xta64\0";

#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec"))]
#[inline(always)]
unsafe fn syscall6(
    nr: usize,
    a0: usize,
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
) -> isize {
    let ret: isize;
    // SAFETY: Linux AArch64 ABI 使用 x0..x5 传参、x8 传系统调用号、svc #0 陷入内核，返回 x0。
    unsafe {
        core::arch::asm!(
            "svc #0",
            in("x8") nr,
            inout("x0") a0 as isize => ret,
            in("x1") a1,
            in("x2") a2,
            in("x3") a3,
            in("x4") a4,
            in("x5") a5,
            options(nostack),
        );
    }
    ret
}

/// 打开 `/dev/xta64`，经 `SHIM_PREPARE_EXECUTION` 创建并映射 4 KiB 只读执行映像，随即关闭临时 FD。
///
/// 成功返回映射基址（非零）；失败返回负的 Linux errno。
#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec"))]
pub fn open_prepare_map(isa: u32, native_code_bitmap: u64) -> Result<usize, isize> {
    let config = ExecutionConfig {
        isa,
        native_code_bitmap,
        ..ExecutionConfig::default()
    };
    // SAFETY: 参数均符合 Linux AArch64 openat/ioctl/mmap/close ABI，FD 在返回前全部关闭。
    unsafe {
        let dev = syscall6(
            SYS_OPENAT,
            AT_FDCWD,
            DEVICE_PATH.as_ptr() as usize,
            O_RDONLY_CLOEXEC,
            0,
            0,
            0,
        );
        if dev < 0 {
            return Err(dev);
        }
        let image = syscall6(
            SYS_IOCTL,
            dev as usize,
            SHIM_PREPARE_EXECUTION as usize,
            core::ptr::addr_of!(config) as usize,
            0,
            0,
            0,
        );
        let _ = syscall6(SYS_CLOSE, dev as usize, 0, 0, 0, 0, 0);
        if image < 0 {
            return Err(image);
        }
        let base = syscall6(
            SYS_MMAP,
            0,
            EXECUTION_IMAGE_SIZE,
            PROT_READ_EXEC,
            MAP_SHARED,
            image as usize,
            0,
        );
        let _ = syscall6(SYS_CLOSE, image as usize, 0, 0, 0, 0, 0);
        if base < 0 && base >= -4095 {
            return Err(base);
        }
        Ok(base as usize)
    }
}

/// 解除 `/dev/xta64` 执行映像映射。
///
/// # Safety
///
/// `base` 必须来自 `open_prepare_map`，且解除映射后不再有线程调用该映像入口。
#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec"))]
pub unsafe fn unmap_image(base: usize) {
    if base != 0 {
        // SAFETY: `base` 与 `EXECUTION_IMAGE_SIZE` 为成对的 mmap 参数。
        unsafe {
            let _ = syscall6(SYS_MUNMAP, base, EXECUTION_IMAGE_SIZE, 0, 0, 0, 0);
        }
    }
}

/// 读取当前线程 TEB 指针（ARM64 / ARM64EC 固定存于 `x18`）。
#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec"))]
#[inline(always)]
pub fn current_teb() -> *mut u8 {
    let teb: usize;
    // SAFETY: ARM64/ARM64EC Windows 与 Wine 固定由 x18 承载当前线程 TEB。
    unsafe {
        core::arch::asm!("mov {}, x18", out(reg) teb, options(pure, nomem, nostack, preserves_flags));
    }
    teb as *mut u8
}

/// 按 `CTR_EL0` 缓存行宽发射 `DC CVAU` + `IC IVAU`（直通 `shim` 全 ISA 代码缓存失效）。
#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec"))]
pub fn flush_icache_range(addr: *const c_void, size: usize) {
    let start = addr as usize;
    if start == 0 || size == 0 {
        return;
    }
    let end = start.saturating_add(size);
    let ctr: usize;
    // SAFETY: `CTR_EL0` 在 EL0 可读，`DC CVAU` / `IC IVAU` / `DSB` / `ISB` 为标准 AArch64 指令维护序列。
    unsafe {
        core::arch::asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack, preserves_flags));
        let dline = 4usize << ((ctr >> 16) & 0xf);
        let iline = 4usize << (ctr & 0xf);

        let mut p = start & !(dline - 1);
        while p < end {
            core::arch::asm!("dc cvau, {}", in(reg) p, options(nostack, preserves_flags));
            p = p.saturating_add(dline);
        }
        core::arch::asm!("dsb ish", options(nostack, preserves_flags));

        let mut p = start & !(iline - 1);
        while p < end {
            core::arch::asm!("ic ivau, {}", in(reg) p, options(nostack, preserves_flags));
            p = p.saturating_add(iline);
        }
        core::arch::asm!("dsb ish", "isb", options(nostack, preserves_flags));
    }
}

#[cfg(not(any(target_arch = "aarch64", target_arch = "arm64ec")))]
pub fn flush_icache_range(_addr: *const c_void, _size: usize) {}

/// 供两个 DLL 全部内存变更/保护变更回调共用的代码缓存失效入口。
#[inline]
pub fn notify_code_range(addr: *const c_void, size: usize) {
    flush_icache_range(addr, size);
}
