//! 进程内原生执行会话的排他许可；跨范围原子只在排空全部执行者后执行一次。
use super::Wake;
use std::{
    io,
    os::fd::{AsFd, AsRawFd, BorrowedFd},
    sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering},
};

#[repr(align(64))]
struct CacheAligned<T>(T);

#[repr(align(64))]
struct ReaderSlot(AtomicU32);

const _: () = {
    assert!(size_of::<ReaderSlot>() == 64);
    assert!(align_of::<ReaderSlot>() == 64);
    assert!(align_of::<CacheAligned<AtomicBool>>() == 64);
    assert!(align_of::<CacheAligned<AtomicU32>>() == 64);
};

const SLOT_COUNT: usize = 256;
static X64_ENABLED: CacheAligned<AtomicBool> = CacheAligned(AtomicBool::new(false));
static WRITER: CacheAligned<AtomicU32> = CacheAligned(AtomicU32::new(0));
static READERS: [ReaderSlot; SLOT_COUNT] = [const { ReaderSlot(AtomicU32::new(0)) }; SLOT_COUNT];
static ALLOCATED: [AtomicU32; SLOT_COUNT] = [const { AtomicU32::new(0) }; SLOT_COUNT];
static HIGH_WATER: AtomicU32 = AtomicU32::new(0);
static WAKES: [AtomicI32; SLOT_COUNT] = [const { AtomicI32::new(-1) }; SLOT_COUNT];
const ACTIVE: u32 = 1;
const NOTIFYING: u32 = 2;

/// 单调启用进程级 x64 排他原子同步；须在首次发布 `/dev/shim` 前配合 `RunControl::suspend` 排空活跃 A64 线程。
pub(in crate::runtime) fn enable_x64() {
    X64_ENABLED.0.store(true, Ordering::SeqCst);
}

#[inline]
pub(in crate::runtime) fn is_x64_enabled() -> bool {
    X64_ENABLED.0.load(Ordering::Acquire)
}

pub(in crate::runtime) struct AtomicSlot {
    index: usize,
    wake: Option<Wake>,
}

pub(in crate::runtime) struct Exclusive(());

impl AtomicSlot {
    pub(in crate::runtime) fn acquire() -> io::Result<Self> {
        for (index, allocated) in ALLOCATED.iter().enumerate() {
            if allocated
                .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                READERS[index].0.store(0, Ordering::Release);
                HIGH_WATER.fetch_max(index as u32 + 1, Ordering::SeqCst);
                return Ok(Self { index, wake: None });
            }
        }
        Err(io::Error::other("native execution reader slots exhausted"))
    }

    pub(in crate::runtime) fn set_wake(&mut self, wake: Wake) {
        WAKES[self.index].store(wake.as_fd().as_raw_fd(), Ordering::Release);
        self.wake = Some(wake);
    }

    pub(in crate::runtime) fn enter(&self) -> io::Result<()> {
        loop {
            let writer = WRITER.0.load(Ordering::SeqCst);
            if writer != 0 {
                Self::wait(&WRITER.0, writer)?;
                continue;
            }
            READERS[self.index].0.store(ACTIVE, Ordering::SeqCst);
            if WRITER.0.load(Ordering::SeqCst) == 0 {
                return Ok(());
            }
            self.release();
        }
    }

    pub(in crate::runtime) fn exclusive(&self) -> io::Result<Exclusive> {
        assert!(
            is_x64_enabled(),
            "atomic_sync::exclusive requires x64 mode to be enabled before entering native code"
        );
        loop {
            match WRITER
                .0
                .compare_exchange(0, 1, Ordering::SeqCst, Ordering::Acquire)
            {
                Ok(_) => break,
                Err(writer) => Self::wait(&WRITER.0, writer)?,
            }
        }
        let exclusive = Exclusive(());
        // 上界、读者发布和写者请求参加同一SC顺序，不能漏掉刚完成入场的新槽。
        let count = HIGH_WATER.load(Ordering::SeqCst) as usize;
        for index in 0..count {
            self.notify(index)?;
        }
        for reader in &READERS[..count] {
            while reader.0.load(Ordering::SeqCst) != 0 {
                Self::wait(&reader.0, ACTIVE)?;
            }
        }
        Ok(exclusive)
    }

    pub(in crate::runtime) fn release(&self) {
        loop {
            match READERS[self.index].0.compare_exchange(
                ACTIVE,
                0,
                Ordering::SeqCst,
                Ordering::Acquire,
            ) {
                Ok(_) | Err(0) => break,
                Err(NOTIFYING) => {
                    if let Err(error) = Self::wait(&READERS[self.index].0, NOTIFYING) {
                        log::error!("failed to retire pinned native execution: {error}");
                        std::process::abort();
                    }
                }
                Err(value) => panic!("invalid native reader state: {value}"),
            }
        }
        if WRITER.0.load(Ordering::SeqCst) != 0 {
            Self::wake(&READERS[self.index].0);
        }
    }

    fn notify(&self, index: usize) -> io::Result<()> {
        if index == self.index
            || READERS[index]
                .0
                .compare_exchange(ACTIVE, NOTIFYING, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
        {
            return Ok(());
        }
        // 活跃调用的退场必须等这个短暂pin释放，因而FD在通知期间不能关闭或复用。
        let fd = WAKES[index].load(Ordering::Acquire);
        let result = if fd >= 0 {
            // SAFETY: NOTIFYING pin保留对应Registration及其私有Wake的所有权。
            let fd = unsafe { BorrowedFd::borrow_raw(fd) };
            loop {
                match Wake::notify_descriptor(fd) {
                    Err(error) if error.raw_os_error() == Some(libc::EINTR) => {}
                    Err(error) if error.raw_os_error() == Some(libc::EAGAIN) => break Ok(()),
                    result => break result,
                }
            }
        } else {
            Ok(())
        };
        READERS[index].0.store(ACTIVE, Ordering::Release);
        Self::wake(&READERS[index].0);
        result
    }

    fn wait(word: &AtomicU32, expected: u32) -> io::Result<()> {
        super::futex::wait(word, expected, super::futex::Scope::Private)
    }

    fn wake(word: &AtomicU32) {
        if let Err(error) = super::futex::wake(word, i32::MAX as u32, super::futex::Scope::Private)
        {
            log::error!("failed to wake native execution waiters: {error}");
            std::process::abort();
        }
    }
}

impl Drop for AtomicSlot {
    fn drop(&mut self) {
        self.release();
        WAKES[self.index].store(-1, Ordering::Release);
        ALLOCATED[self.index].store(0, Ordering::Release);
    }
}

impl Drop for Exclusive {
    fn drop(&mut self) {
        WRITER.0.store(0, Ordering::SeqCst);
        AtomicSlot::wake(&WRITER.0);
    }
}
