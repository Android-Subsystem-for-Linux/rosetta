//! 在 Go 运行时初始化前预留 Android worker 的客体地址空间。
//!
//! 底板是未扩容的 memfd 共享映射。读取越过文件末尾由 Linux 产生
//! SIGBUS；Gum 即使把不可读页设为可读，也不会把未提交页变成零页。

use core::sync::atomic::{AtomicU64, Ordering};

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
    let _ = raw_syscall(libc::SYS_close as u64, [fd as u64, 0, 0, 0, 0, 0]);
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
