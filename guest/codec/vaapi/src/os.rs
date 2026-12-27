//! Linux `MAP_SHARED` raw-pointer guard and `ioctl` retry wrapper local to `asl-vaapi`.

use std::ffi::c_void;
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::ptr::{self, NonNull};

use rustix::mm::{MapFlags, ProtFlags, mmap, munmap};

/// Invokes a V4L2/dma-buf ioctl, retrying on `EINTR` (and `EAGAIN` when `retry_eagain` is set).
///
/// # Safety
/// `fd` must be a live open descriptor appropriate for `req`, and `arg` must match the Linux
/// kernel UAPI struct layout expected by `req`.
pub(crate) unsafe fn ioctl_retry<T>(
    fd: BorrowedFd<'_>,
    req: libc::c_ulong,
    arg: &mut T,
    retry_eagain: bool,
) -> io::Result<()> {
    loop {
        // SAFETY: Caller guarantees `fd` is valid for `req` and `arg` matches the kernel ABI.
        let rc = unsafe { libc::ioctl(fd.as_raw_fd(), req as _, ptr::from_mut(arg)) };
        if rc == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        let raw = err.raw_os_error();
        if raw == Some(libc::EINTR) || (retry_eagain && raw == Some(libc::EAGAIN)) {
            continue;
        }
        return Err(err);
    }
}

/// Owned raw-pointer `MAP_SHARED` mapping that unmaps on `Drop` without exposing Rust slice
/// references across shared V4L2/dma-buf memory.
pub(crate) struct RawMmap {
    ptr: NonNull<c_void>,
    len: usize,
}

// SAFETY: `RawMmap` owns a process-wide kernel VMA; callers synchronize concurrent access.
unsafe impl Send for RawMmap {}

impl RawMmap {
    /// Maps `len` bytes of `fd` starting at `offset` with `MAP_SHARED`.
    ///
    /// # Safety
    /// `fd` must back at least `offset + len` valid addressable bytes (or be a V4L2 mmap offset
    /// validated by the kernel driver).
    pub(crate) unsafe fn map_shared(
        fd: BorrowedFd<'_>,
        len: usize,
        prot: ProtFlags,
        offset: u64,
    ) -> io::Result<Self> {
        // SAFETY: Caller upholds `fd` backing-size preconditions; null address lets the kernel pick
        // a fresh non-overlapping VMA.
        let raw = unsafe { mmap(ptr::null_mut(), len, prot, MapFlags::SHARED, fd, offset) }
            .map_err(io::Error::from)?;
        let ptr =
            NonNull::new(raw).ok_or_else(|| io::Error::other("mmap returned null pointer"))?;
        Ok(Self { ptr, len })
    }

    pub(crate) fn as_u8_ptr(&self) -> *mut u8 {
        self.ptr.as_ptr().cast::<u8>()
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }
}

impl Drop for RawMmap {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` and `self.len` came from `rustix::mm::mmap` in `map_shared` and are
        // unmapped exactly once here.
        let _ = unsafe { munmap(self.ptr.as_ptr(), self.len) };
    }
}
