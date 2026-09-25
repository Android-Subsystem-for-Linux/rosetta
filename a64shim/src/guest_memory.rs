//! 在 Go 运行时初始化前预留 Android worker 的客体地址空间。
//!
//! 底板是未扩容的 memfd 共享映射。读取越过文件末尾由 Linux 产生
//! SIGBUS；Gum 即使把不可读页设为可读，也不会把未提交页变成零页。

use core::sync::atomic::{AtomicI32, AtomicU64, Ordering};

use crate::syscall_thread::raw_syscall;

const GUEST_LO: u64 = 4 * 1024 * 1024 * 1024;
const CANDIDATE_HI: [u64; 5] = [
    256 * 1024 * 1024 * 1024,
    128 * 1024 * 1024 * 1024,
    64 * 1024 * 1024 * 1024,
    32 * 1024 * 1024 * 1024,
    16 * 1024 * 1024 * 1024,
];

static WINDOW_LO: AtomicU64 = AtomicU64::new(0);
static WINDOW_HI: AtomicU64 = AtomicU64::new(0);
static BACKING_FD: AtomicI32 = AtomicI32::new(-1);

extern "C" fn reserve_early() {
    let name = b"rosetta-guest-window\0";
    let fd = raw_syscall(
        libc::SYS_memfd_create as u64,
        [name.as_ptr() as u64, libc::MFD_CLOEXEC as u64, 0, 0, 0, 0],
    );
    if fd < 0 {
        return;
    }
    for hi in CANDIDATE_HI {
        let mapped = raw_syscall(
            libc::SYS_mmap as u64,
            [
                GUEST_LO,
                hi - GUEST_LO,
                libc::PROT_NONE as u64,
                (libc::MAP_SHARED | crate::cbinding::ndk_signals::MAP_FIXED_NOREPLACE as i32)
                    as u64,
                fd as u64,
                0,
            ],
        );
        if mapped == GUEST_LO as i64 {
            BACKING_FD.store(fd as i32, Ordering::Release);
            WINDOW_LO.store(GUEST_LO, Ordering::Release);
            WINDOW_HI.store(hi, Ordering::Release);
            break;
        }
        if mapped >= 0 {
            let _ = raw_syscall(
                libc::SYS_munmap as u64,
                [mapped as u64, hi - GUEST_LO, 0, 0, 0, 0],
            );
        }
    }
    if BACKING_FD.load(Ordering::Acquire) < 0 {
        let _ = raw_syscall(libc::SYS_close as u64, [fd as u64, 0, 0, 0, 0, 0]);
    }
}

#[used]
#[unsafe(link_section = ".init_array.00101")]
static EARLY_RESERVE: extern "C" fn() = reserve_early;

/// 使静态链接器拉入包含预留构造器的对象文件。
#[unsafe(no_mangle)]
pub extern "C" fn rosetta_early_reserve() {}

pub fn bounds() -> Option<(u64, u64)> {
    let hi = WINDOW_HI.load(Ordering::Acquire);
    if hi == 0 {
        return None;
    }
    Some((WINDOW_LO.load(Ordering::Acquire), hi))
}

/// 用同一空 memfd 恢复解除映射后的底板。MAP_FIXED 一步替换旧映射，
/// 不在两个系统调用之间留下可被其他线程观察到的地址空洞。
pub fn restore_unmapped(addr: u64, len: u64) -> i64 {
    let Some((lo, hi)) = bounds() else {
        return -(libc::ENODEV as i64);
    };
    let Some(end) = addr.checked_add(len) else {
        return -(libc::EINVAL as i64);
    };
    if len == 0 || addr & 4095 != 0 || addr < lo || end > hi {
        return -(libc::EINVAL as i64);
    }
    let fd = BACKING_FD.load(Ordering::Acquire);
    if fd < 0 {
        return -(libc::ENODEV as i64);
    }
    let mapped = raw_syscall(
        libc::SYS_mmap as u64,
        [
            addr,
            len,
            libc::PROT_NONE as u64,
            (libc::MAP_SHARED | libc::MAP_FIXED) as u64,
            fd as u64,
            0,
        ],
    );
    if mapped == addr as i64 { 0 } else { mapped }
}

/// 低地址不在空 memfd 底板内，仍按 Linux munmap 处理；高地址用
/// 底板替换，保持 Gum 在未映射客体页取指时的 SIGBUS 边界。
pub fn unmap_guest(addr: u64, len: u64) -> i64 {
    let Some((lo, hi)) = bounds() else {
        return -(libc::ENODEV as i64);
    };
    let Some(end) = addr.checked_add(len) else {
        return -(libc::EINVAL as i64);
    };
    if len == 0 || end > hi {
        return -(libc::EINVAL as i64);
    }
    if end <= lo {
        return raw_syscall(libc::SYS_munmap as u64, [addr, len, 0, 0, 0, 0]);
    }
    if addr >= lo {
        return restore_unmapped(addr, len);
    }
    let low = raw_syscall(libc::SYS_munmap as u64, [addr, lo - addr, 0, 0, 0, 0]);
    if low < 0 {
        return low;
    }
    restore_unmapped(lo, end - lo)
}
