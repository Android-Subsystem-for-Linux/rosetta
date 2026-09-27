//! 每个执行进程独立预留客体窗口；sentry 只看到逻辑容量。
//!
//! 底板是未扩容的 memfd 共享映射。读取越过文件末尾由 Linux 产生
//! SIGBUS；Gum 即使把不可读页设为可读，也不会把未提交页变成零页。

use core::sync::atomic::{AtomicI32, AtomicU64, Ordering};

use crate::sys::raw_syscall;

const CAPACITIES: [u64; 7] = [
    16 << 40,
    8 << 40,
    4 << 40,
    2 << 40,
    1 << 40,
    512 << 30,
    256 << 30,
];

static HOST_BASE: AtomicU64 = AtomicU64::new(0);
static LOGICAL_LIMIT: AtomicU64 = AtomicU64::new(0);
static BACKING_FD: AtomicI32 = AtomicI32::new(-1);

extern "C" fn reserve_early() {
    if LOGICAL_LIMIT.load(Ordering::Acquire) != 0 {
        return;
    }
    let name = b"rosetta-guest-window\0";
    let fd = raw_syscall(
        libc::SYS_memfd_create as u64,
        [name.as_ptr() as u64, libc::MFD_CLOEXEC as u64, 0, 0, 0, 0],
    );
    if fd < 0 {
        return;
    }
    for capacity in CAPACITIES {
        let mapped = raw_syscall(
            libc::SYS_mmap as u64,
            [
                0,
                capacity,
                libc::PROT_NONE as u64,
                (libc::MAP_SHARED | libc::MAP_NORESERVE) as u64,
                fd as u64,
                0,
            ],
        );
        if mapped > 0 && (mapped as u64).checked_add(capacity).is_some() {
            BACKING_FD.store(fd as i32, Ordering::Release);
            HOST_BASE.store(mapped as u64, Ordering::Release);
            LOGICAL_LIMIT.store(capacity, Ordering::Release);
            break;
        }
        if mapped >= 0 {
            let _ = raw_syscall(
                libc::SYS_munmap as u64,
                [mapped as u64, capacity, 0, 0, 0, 0],
            );
        }
    }
    if BACKING_FD.load(Ordering::Acquire) < 0 {
        let _ = raw_syscall(libc::SYS_close as u64, [fd as u64, 0, 0, 0, 0, 0]);
    }
}

#[cfg(not(feature = "direct-probes"))]
#[used]
#[unsafe(link_section = ".init_array.00101")]
static EARLY_RESERVE: extern "C" fn() = reserve_early;

#[cfg(feature = "direct-probes")]
pub fn reserve_for_probe() {
    reserve_early();
}

/// 使静态链接器拉入包含预留构造器的对象文件。
#[unsafe(no_mangle)]
pub extern "C" fn rosetta_early_reserve() {}

pub fn bounds() -> Option<(u64, u64)> {
    let limit = LOGICAL_LIMIT.load(Ordering::Acquire);
    if limit == 0 {
        return None;
    }
    Some((0, limit))
}

pub fn host_bounds() -> Option<(u64, u64)> {
    let (_, limit) = bounds()?;
    let base = HOST_BASE.load(Ordering::Acquire);
    Some((base, base.checked_add(limit)?))
}

pub fn host_address(logical: u64, len: u64) -> Option<u64> {
    let (_, limit) = bounds()?;
    let end = logical.checked_add(len)?;
    if len == 0 || end > limit {
        return None;
    }
    HOST_BASE.load(Ordering::Acquire).checked_add(logical)
}

pub fn logical_address(host: u64) -> Option<u64> {
    let (base, end) = host_bounds()?;
    if host < base || host >= end {
        return None;
    }
    Some(host - base)
}

/// 用同一空 memfd 恢复解除映射后的底板。MAP_FIXED 一步替换旧映射，
/// 不在两个系统调用之间留下可被其他线程观察到的地址空洞。
pub fn restore_unmapped(logical: u64, len: u64) -> i64 {
    let Some((_, limit)) = bounds() else {
        return -(libc::ENODEV as i64);
    };
    if logical & 4095 != 0
        || len & 4095 != 0
        || len == 0
        || logical.checked_add(len).is_none_or(|end| end > limit)
    {
        return -(libc::EINVAL as i64);
    }
    let Some(host) = host_address(logical, len) else {
        return -(libc::ENODEV as i64);
    };
    let fd = BACKING_FD.load(Ordering::Acquire);
    if fd < 0 {
        return -(libc::ENODEV as i64);
    }
    let mapped = raw_syscall(
        libc::SYS_mmap as u64,
        [
            host,
            len,
            libc::PROT_NONE as u64,
            (libc::MAP_SHARED | libc::MAP_FIXED) as u64,
            fd as u64,
            0,
        ],
    );
    if mapped == host as i64 { 0 } else { mapped }
}

/// MAP_FIXED 一步恢复未扩容 memfd，guest 解除映射不把虚拟窗口还给宿主。
pub fn unmap_guest(logical: u64, len: u64) -> i64 {
    restore_unmapped(logical, len)
}
