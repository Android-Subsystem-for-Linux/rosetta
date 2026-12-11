//! Linux futex 底层封装：显式区分进程内（Private）与跨进程共享（Shared）作用域。
use std::{io, ptr, sync::atomic::AtomicU32};

#[derive(Clone, Copy)]
pub(in crate::runtime) enum Scope {
    Private,
    Shared,
}

impl Scope {
    fn flag(self) -> libc::c_int {
        match self {
            Self::Private => libc::FUTEX_PRIVATE_FLAG,
            Self::Shared => 0,
        }
    }
}

/// 原始 `FUTEX_WAIT`，保留 `EINTR`/`EAGAIN` 供调用方自行处理。
pub(in crate::runtime) fn wait_raw(
    word: &AtomicU32,
    expected: u32,
    scope: Scope,
) -> io::Result<()> {
    // SAFETY: `word` 是有效对齐的 32 位原子字，超时指针为空表示无限等待。
    let result = unsafe {
        libc::syscall(
            libc::SYS_futex,
            word.as_ptr(),
            libc::FUTEX_WAIT | scope.flag(),
            expected,
            ptr::null::<libc::timespec>(),
        )
    };
    outcome(result).map(|_| ())
}

/// 常规 `FUTEX_WAIT`，将 `EINTR`/`EAGAIN` 视为正常唤醒并交回调用方重检条件。
pub(in crate::runtime) fn wait(word: &AtomicU32, expected: u32, scope: Scope) -> io::Result<()> {
    match wait_raw(word, expected, scope) {
        Err(error) if matches!(error.raw_os_error(), Some(libc::EINTR | libc::EAGAIN)) => Ok(()),
        other => other,
    }
}

pub(in crate::runtime) fn wake(word: &AtomicU32, count: u32, scope: Scope) -> io::Result<usize> {
    // SAFETY: `word` 是有效对齐的 32 位原子字，内核仅按 futex key 唤醒等待者。
    let result = unsafe {
        libc::syscall(
            libc::SYS_futex,
            word.as_ptr(),
            libc::FUTEX_WAKE | scope.flag(),
            count,
        )
    };
    outcome(result)
}

pub(in crate::runtime) fn cmp_requeue_shared(
    word: &AtomicU32,
    wake_count: u32,
    requeue_count: usize,
    other: &AtomicU32,
    expected: u32,
) -> io::Result<usize> {
    // SAFETY: 两个用户 word 均有效对齐且只读；非 PI CMP_REQUEUE 在同一 futex 锁内比较并唤醒。
    let result = unsafe {
        libc::syscall(
            libc::SYS_futex,
            word.as_ptr(),
            libc::FUTEX_CMP_REQUEUE,
            wake_count,
            requeue_count,
            other.as_ptr(),
            expected,
        )
    };
    outcome(result)
}

fn outcome(result: libc::c_long) -> io::Result<usize> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result as usize)
    }
}
