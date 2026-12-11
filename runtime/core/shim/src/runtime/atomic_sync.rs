//! 进程内原生执行会话的排他许可；跨范围原子只在排空全部执行者后执行一次。
use super::Wake;
use std::{
    io,
    os::fd::{AsFd, AsRawFd, BorrowedFd},
    sync::atomic::{AtomicI32, AtomicU32, Ordering},
};

const SLOT_COUNT: usize = 256;
static WRITER: AtomicU32 = AtomicU32::new(0);
static READERS: [AtomicU32; SLOT_COUNT] = [const { AtomicU32::new(0) }; SLOT_COUNT];
static ALLOCATED: [AtomicU32; SLOT_COUNT] = [const { AtomicU32::new(0) }; SLOT_COUNT];
static HIGH_WATER: AtomicU32 = AtomicU32::new(0);
static WAKES: [AtomicI32; SLOT_COUNT] = [const { AtomicI32::new(-1) }; SLOT_COUNT];
const ACTIVE: u32 = 1;
const NOTIFYING: u32 = 2;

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
                READERS[index].store(0, Ordering::Release);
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
            let writer = WRITER.load(Ordering::SeqCst);
            if writer != 0 {
                Self::wait(&WRITER, writer)?;
                continue;
            }
            READERS[self.index].store(ACTIVE, Ordering::SeqCst);
            if WRITER.load(Ordering::SeqCst) == 0 {
                return Ok(());
            }
            self.release();
        }
    }

    pub(in crate::runtime) fn exclusive(&self) -> io::Result<Exclusive> {
        loop {
            match WRITER.compare_exchange(0, 1, Ordering::SeqCst, Ordering::Acquire) {
                Ok(_) => break,
                Err(writer) => Self::wait(&WRITER, writer)?,
            }
        }
        let exclusive = Exclusive(());
        // 上界、读者发布和写者请求参加同一SC顺序，不能漏掉刚完成入场的新槽。
        let count = HIGH_WATER.load(Ordering::SeqCst) as usize;
        for index in 0..count {
            self.notify(index)?;
        }
        for reader in &READERS[..count] {
            while reader.load(Ordering::SeqCst) != 0 {
                Self::wait(reader, ACTIVE)?;
            }
        }
        Ok(exclusive)
    }

    pub(in crate::runtime) fn release(&self) {
        loop {
            match READERS[self.index].compare_exchange(
                ACTIVE,
                0,
                Ordering::SeqCst,
                Ordering::Acquire,
            ) {
                Ok(_) | Err(0) => break,
                Err(NOTIFYING) => {
                    if let Err(error) = Self::wait(&READERS[self.index], NOTIFYING) {
                        log::error!("failed to retire pinned native execution: {error}");
                        std::process::abort();
                    }
                }
                Err(value) => panic!("invalid native reader state: {value}"),
            }
        }
        if WRITER.load(Ordering::SeqCst) != 0 {
            Self::wake(&READERS[self.index]);
        }
    }

    fn notify(&self, index: usize) -> io::Result<()> {
        if index == self.index
            || READERS[index]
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
        READERS[index].store(ACTIVE, Ordering::Release);
        Self::wake(&READERS[index]);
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
        WRITER.store(0, Ordering::SeqCst);
        AtomicSlot::wake(&WRITER);
    }
}
