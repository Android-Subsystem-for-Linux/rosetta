//! Shared internal utilities for `asl-display`: lock unpoisoning, raw-pointer RAII `mmap`,
//! and `EINTR`-retrying `pread` loops.

use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::os::fd::BorrowedFd;
use std::ptr::{NonNull, null_mut};
use std::sync::{
    Condvar, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard,
};

use rustix::io::{Errno, pread};
use rustix::mm::{MapFlags, ProtFlags, mmap, munmap};

/// Recovers from poisoned `Mutex` guards across display threads without panicking.
pub(crate) trait MutexUnpoisonExt<T> {
    fn lock_unpoison(&self) -> MutexGuard<'_, T>;
}

impl<T> MutexUnpoisonExt<T> for Mutex<T> {
    fn lock_unpoison(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Recovers from poisoned `RwLock` guards across display threads without panicking.
#[allow(dead_code, reason = "paired read/write extension methods for RwLock")]
pub(crate) trait RwLockUnpoisonExt<T> {
    fn read_unpoison(&self) -> RwLockReadGuard<'_, T>;
    fn write_unpoison(&self) -> RwLockWriteGuard<'_, T>;
}

impl<T> RwLockUnpoisonExt<T> for RwLock<T> {
    fn read_unpoison(&self) -> RwLockReadGuard<'_, T> {
        self.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write_unpoison(&self) -> RwLockWriteGuard<'_, T> {
        self.write().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Recovers from poisoned `Condvar::wait` guards without panicking.
#[allow(dead_code, reason = "used by Android KumquatServer shutdown drain")]
pub(crate) trait CondvarUnpoisonExt {
    fn wait_unpoison<'a, T>(&self, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T>;
}

impl CondvarUnpoisonExt for Condvar {
    fn wait_unpoison<'a, T>(&self, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
        self.wait(guard).unwrap_or_else(PoisonError::into_inner)
    }
}

/// Owned raw-pointer `MAP_SHARED` mapping that unmaps on `Drop` without constructing Rust slice
/// references over shared IPC/hardware memory.
pub(crate) struct RawMmap {
    ptr: NonNull<c_void>,
    len: usize,
}

// SAFETY: `RawMmap` owns a process-wide kernel VMA; callers synchronize concurrent memory access.
unsafe impl Send for RawMmap {}
// SAFETY: Shared memory access goes through raw pointers or atomics chosen by the owner.
unsafe impl Sync for RawMmap {}

impl RawMmap {
    /// Maps `len` bytes of `fd` at offset 0 via `MAP_SHARED`.
    ///
    /// # Safety
    /// `fd` must back at least `len` addressable bytes for the lifetime of this mapping.
    pub(crate) unsafe fn map_shared(
        fd: BorrowedFd<'_>,
        len: usize,
        prot: ProtFlags,
        label: &str,
    ) -> Result<Self, String> {
        // SAFETY: Caller guarantees `fd` backs at least `len` bytes; null addr chooses a fresh VMA.
        let raw = unsafe { mmap(null_mut(), len, prot, MapFlags::SHARED, fd, 0) }
            .map_err(|e| format!("mmap {label} ({len} bytes) failed: {e}"))?;
        let ptr = NonNull::new(raw).ok_or_else(|| format!("mmap {label} returned null"))?;
        Ok(Self { ptr, len })
    }

    pub(crate) fn as_ptr(&self) -> *mut c_void {
        self.ptr.as_ptr()
    }
}

impl Drop for RawMmap {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` and `self.len` came from `rustix::mm::mmap` in `map_shared`.
        let _ = unsafe { munmap(self.ptr.as_ptr(), self.len) };
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum PreadError {
    Truncated,
    Io,
}

/// Reads exactly `dst.len()` bytes from `fd` starting at `offset`, retrying on `EINTR`.
#[allow(dead_code, reason = "used by Android Native2dStore and VideoServer")]
pub(crate) fn pread_exact_bytes(
    fd: BorrowedFd<'_>,
    dst: &mut [u8],
    offset: u64,
) -> Result<(), PreadError> {
    let mut off = 0usize;
    while off < dst.len() {
        match pread(fd, &mut dst[off..], offset + off as u64) {
            Ok(0) => return Err(PreadError::Truncated),
            Ok(n) => off += n,
            Err(Errno::INTR) => {}
            Err(_) => return Err(PreadError::Io),
        }
    }
    Ok(())
}

/// Reads up to `dst.len()` bytes from `fd` starting at `offset`, retrying on `EINTR` and stopping
/// cleanly on short EOF.
#[allow(dead_code, reason = "used by Android VideoServer")]
pub(crate) fn pread_all_or_eof(
    fd: BorrowedFd<'_>,
    dst: &mut [u8],
    offset: u64,
) -> Result<usize, Errno> {
    let mut filled = 0usize;
    while filled < dst.len() {
        match pread(fd, &mut dst[filled..], offset + filled as u64) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(Errno::INTR) => {}
            Err(err) => return Err(err),
        }
    }
    Ok(filled)
}

/// Reads exactly `dst.len()` bytes into an uninitialized buffer, retrying on `EINTR`.
#[allow(dead_code, reason = "used by Android Native2dStore SHM uploads")]
pub(crate) fn pread_exact_uninit<'a>(
    fd: BorrowedFd<'_>,
    dst: &'a mut [MaybeUninit<u8>],
    mut offset: u64,
) -> Result<&'a [u8], PreadError> {
    let mut pos = 0usize;
    while pos < dst.len() {
        let (init, _) = match pread(fd, &mut dst[pos..], offset) {
            Ok(pair) => pair,
            Err(Errno::INTR) => continue,
            Err(_) => return Err(PreadError::Io),
        };
        if init.is_empty() {
            return Err(PreadError::Truncated);
        }
        let n = init.len();
        pos += n;
        offset += n as u64;
    }
    // SAFETY: Loop exits only when `pos == dst.len()`, so every byte in `dst` is initialized.
    Ok(unsafe { std::slice::from_raw_parts(dst.as_ptr().cast::<u8>(), dst.len()) })
}
