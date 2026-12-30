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

/// 打开 `/dev/xta64`，经 `SHIM_PREPARE_EXECUTION` 创建并映射 16 KiB 只读执行映像，随即关闭临时 FD。
///
/// 成功返回映射基址（非零）；失败返回负的 Linux errno。
#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec"))]
pub fn open_prepare_map(
    isa: u32,
    native_code_bitmap: u64,
    native_code_va_limit: u64,
) -> Result<usize, isize> {
    let config = ExecutionConfig {
        isa,
        native_code_bitmap,
        native_code_va_limit,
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

/// 供两个 DLL 全部可执行内存变更回调共用的代码缓存失效入口。
#[inline]
pub fn notify_code_range(addr: *const c_void, size: usize) {
    flush_icache_range(addr, size);
}

/// 仅对可读且可执行、未带 `PAGE_GUARD` 的映射执行 `DC CVAU` + `IC IVAU`（避免对不可读/守卫页触发 `SIGSEGV`）。
#[inline]
pub const fn is_readable_exec_protect(protect: u32) -> bool {
    (protect & crate::abi::PAGE_EXECUTE_READ_MASK) != 0 && (protect & crate::abi::PAGE_GUARD) == 0
}

#[inline]
pub fn is_current_process(handle: *mut c_void) -> bool {
    // `NtTerminateProcess(NULL, status)` 仅终止其余线程并保留当前线程继续运行退出回调，
    // 不能视为当前进程已销毁而提前卸载 `/dev/xta64` 映像。
    handle as isize == crate::abi::CURRENT_PROCESS
}

#[inline]
pub fn is_current_thread(handle: *mut c_void) -> bool {
    handle.is_null() || handle as isize == crate::abi::CURRENT_THREAD
}

/// 分配 16 KiB 读写内存（`zero_bits` 控制 32 位地址上界，失败返回 NTSTATUS）。
///
/// 按 16 KiB 提交以匹配 16 KiB 宿主内核物理页粒度，避免 Wine 仿真器热结构退化为 Mixed 页。
///
/// # Safety
///
/// 仅在 Windows/Wine 进程 `ntdll.dll` 已就绪后调用。
#[cfg(target_os = "windows")]
pub unsafe fn alloc_rw_page(zero_bits: u64) -> Result<*mut c_void, i32> {
    use crate::abi::{CURRENT_PROCESS, MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, STATUS_NO_MEMORY};
    let mut base: *mut c_void = core::ptr::null_mut();
    let mut size: u64 = 16384;
    // SAFETY: 参数为有效栈槽；`NtAllocateVirtualMemory` 由 `ntdll.dll` 导入。
    let st = unsafe {
        crate::ffi::NtAllocateVirtualMemory(
            CURRENT_PROCESS as *mut c_void,
            &mut base,
            zero_bits,
            &mut size,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        )
    };
    if st < 0 || base.is_null() {
        Err(if st < 0 { st } else { STATUS_NO_MEMORY })
    } else {
        Ok(base)
    }
}

/// 释放由 `alloc_rw_page` 分配的整页内存。
///
/// # Safety
///
/// `base` 必须来自 `alloc_rw_page` 且不再被任何线程访问。
#[cfg(target_os = "windows")]
pub unsafe fn free_page(mut base: *mut c_void) {
    use crate::abi::{CURRENT_PROCESS, MEM_RELEASE};
    if !base.is_null() {
        let mut size: u64 = 0;
        // SAFETY: 按 `MEM_RELEASE` 约定 `size = 0` 释放整段保留区。
        unsafe {
            let _ = crate::ffi::NtFreeVirtualMemory(
                CURRENT_PROCESS as *mut c_void,
                &mut base,
                &mut size,
                MEM_RELEASE,
            );
        }
    }
}

/// 分配 16 KiB 桩代码页、按 `(offset, bytes)` 写入后切换为 `PAGE_EXECUTE_READ` 并刷新指令缓存。
///
/// # Safety
///
/// 调用方保证全部 `(offset, bytes)` 不越出 16 KiB 页范围，且运行在 Windows/Wine 进程内。
#[cfg(target_os = "windows")]
pub unsafe fn alloc_rx_stub_page(
    zero_bits: u64,
    writes: &[(usize, &[u8])],
) -> Result<*mut c_void, i32> {
    use crate::abi::{CURRENT_PROCESS, PAGE_EXECUTE_READ};
    // SAFETY: 写入位于刚分配的 16 KiB 读写页内；任一阶段失败自动释放防泄漏。
    unsafe {
        let mut base = alloc_rw_page(zero_bits)?;
        for &(offset, bytes) in writes {
            core::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                base.cast::<u8>().add(offset),
                bytes.len(),
            );
        }
        let mut size: u64 = 16384;
        let mut old_prot = 0u32;
        let st = crate::ffi::NtProtectVirtualMemory(
            CURRENT_PROCESS as *mut c_void,
            &mut base,
            &mut size,
            PAGE_EXECUTE_READ,
            &mut old_prot,
        );
        if st < 0 {
            free_page(base);
            return Err(st);
        }
        flush_icache_range(base, 64);
        Ok(base)
    }
}
