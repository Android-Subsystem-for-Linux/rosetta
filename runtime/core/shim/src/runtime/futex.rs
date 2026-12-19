//! Linux futex 底层封装与进程内缓存行对齐同步原语：显式区分 Private 与 Shared 作用域。
#![forbid(unsafe_code)]

use rustix::thread::futex::{self, Flags};
use std::{io, sync::atomic::AtomicU32};

pub(in crate::runtime) const SLOT_COUNT: usize = 256;

#[repr(align(64))]
pub(in crate::runtime) struct CacheAligned<T>(pub(in crate::runtime) T);

#[repr(align(64))]
pub(in crate::runtime) struct ReaderSlot(pub(in crate::runtime) AtomicU32);

const _: () = {
    assert!(size_of::<ReaderSlot>() == 64);
    assert!(align_of::<ReaderSlot>() == 64);
    assert!(align_of::<CacheAligned<AtomicU32>>() == 64);
};

#[derive(Clone, Copy)]
pub(in crate::runtime) enum Scope {
    Private,
    Shared,
}

impl Scope {
    const fn flags(self) -> Flags {
        match self {
            Self::Private => Flags::PRIVATE,
            Self::Shared => Flags::empty(),
        }
    }
}

/// 常规 `FUTEX_WAIT`，将 `EINTR`/`EAGAIN` 视为正常唤醒并交回调用方重检条件。
pub(in crate::runtime) fn wait(word: &AtomicU32, expected: u32, scope: Scope) -> io::Result<()> {
    match futex::wait(word, scope.flags(), expected, None) {
        Ok(()) | Err(rustix::io::Errno::INTR | rustix::io::Errno::AGAIN) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub(in crate::runtime) fn wake(word: &AtomicU32, count: u32, scope: Scope) -> io::Result<usize> {
    futex::wake(word, scope.flags(), count).map_err(io::Error::from)
}

/// 唤醒全部进程内等待者；无法恢复的 futex 失败直接中止进程，避免死锁挂起。
pub(in crate::runtime) fn wake_all_private_or_abort(word: &AtomicU32, context: &str) {
    if let Err(error) = wake(word, i32::MAX as u32, Scope::Private) {
        log::error!("failed to wake {context}: {error}");
        std::process::abort();
    }
}
