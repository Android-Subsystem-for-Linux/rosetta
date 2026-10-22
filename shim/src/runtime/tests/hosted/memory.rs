use super::*;
use std::{ffi::CStr, os::fd::FromRawFd};

/// 测试 Sentry 自己的 memfd/RW alias，独立于 Executor 的地址空间所有者。
pub(super) struct Memory {
    pub fd: OwnedFd,
    base: u64,
    length: usize,
}

impl Memory {
    pub fn new(name: &CStr, length: u64) -> Self {
        let fd = rustix::fs::memfd_create(name, rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        rustix::fs::ftruncate(&fd, length).unwrap();
        let pointer = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                length as usize,
                RW,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        assert_ne!(pointer, libc::MAP_FAILED);
        Self {
            fd,
            base: pointer as u64,
            length: length as usize,
        }
    }

    pub fn pointer(&self, offset: u64, length: usize) -> *mut u8 {
        assert!(offset as usize + length <= self.length);
        (self.base + offset) as *mut u8
    }

    pub fn read<T: Copy>(&self, offset: u64) -> T {
        unsafe {
            self.pointer(offset, size_of::<T>())
                .cast::<T>()
                .read_volatile()
        }
    }

    pub fn write<T: Copy>(&self, offset: u64, value: T) {
        unsafe {
            self.pointer(offset, size_of::<T>())
                .cast::<T>()
                .write_volatile(value)
        };
    }

    pub fn fill(&self, offset: u64, length: usize, byte: u8) {
        unsafe { self.pointer(offset, length).write_bytes(byte, length) };
    }

    pub fn words(&self, offset: u64, words: &[u32]) {
        for (index, word) in words.iter().enumerate() {
            self.write(offset + index as u64 * 4, *word);
        }
    }

    pub fn word(&self, offset: u64) -> &AtomicU32 {
        unsafe { &*self.pointer(offset, size_of::<AtomicU32>()).cast() }
    }

    pub fn wide(&self, offset: u64) -> &AtomicU64 {
        unsafe { &*self.pointer(offset, size_of::<AtomicU64>()).cast() }
    }

    pub fn pipe() -> (OwnedFd, OwnedFd) {
        let mut fds = [-1; 2];
        assert_eq!(
            unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) },
            0
        );
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.base as *mut libc::c_void, self.length) };
    }
}
