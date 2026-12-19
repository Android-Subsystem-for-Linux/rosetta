//! Shared guest Linux DRM / virtio-gpu / syncobj / dma-buf UAPI bindings, FourCC constants,
//! ioctl retry helpers, inode identity lookup, and raw-pointer RAII `mmap` guard.

pub use asl_abi_kms::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ABGR2101010, DRM_FORMAT_ABGR16161616F, DRM_FORMAT_ARGB8888,
    DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_NV12, DRM_FORMAT_P010,
    DRM_FORMAT_XBGR8888, DRM_FORMAT_XBGR2101010, DRM_FORMAT_XRGB8888, fourcc,
};

#[cfg(all(target_os = "linux", feature = "linux-uapi"))]
#[allow(
    dead_code,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    clippy::all,
    reason = "bindgen-generated Linux DRM/virtgpu/dma-buf UAPI bindings"
)]
pub mod sys {
    include!(concat!(env!("OUT_DIR"), "/drm_uapi_sys.rs"));
}

#[cfg(target_os = "linux")]
mod linux {
    use std::ffi::c_void;
    use std::io;
    use std::os::fd::{AsRawFd, BorrowedFd};
    use std::ptr::{self, NonNull};

    use rustix::fs::fstat;
    use rustix::mm::{MapFlags, ProtFlags, mmap, munmap};

    /// Invokes a DRM/dma-buf ioctl, retrying on `EINTR` (and `EAGAIN` when `retry_eagain` is set).
    ///
    /// # Safety
    /// `fd` must be a live open descriptor appropriate for `req`, and `arg` must match the Linux
    /// kernel UAPI struct layout expected by `req`.
    pub unsafe fn ioctl_retry<T>(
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

    /// Returns `(st_dev, st_ino)` for `fd` via `fstat`, identifying the underlying kernel object
    /// across duplicated file descriptors.
    pub fn fd_inode_id(fd: BorrowedFd<'_>) -> Option<(u64, u64)> {
        let st = fstat(fd).ok()?;
        Some((st.st_dev, st.st_ino))
    }

    /// Owned raw-pointer `MAP_SHARED` mapping that unmaps on `Drop` without exposing Rust slice
    /// references across shared hardware/IPC memory.
    pub struct RawMmap {
        ptr: NonNull<c_void>,
        len: usize,
    }

    // SAFETY: `RawMmap` owns a process-wide kernel VMA; callers synchronize concurrent access.
    unsafe impl Send for RawMmap {}

    impl RawMmap {
        /// Maps `len` bytes of `fd` starting at `offset` with `MAP_SHARED`.
        ///
        /// # Safety
        /// `fd` must back at least `offset + len` valid addressable bytes (or be a GEM/V4L2 mmap
        /// offset validated by the kernel driver).
        pub unsafe fn map_shared(
            fd: BorrowedFd<'_>,
            len: usize,
            prot: ProtFlags,
            offset: u64,
        ) -> io::Result<Self> {
            // SAFETY: Caller upholds `fd` backing-size preconditions; null address lets the kernel
            // pick a fresh non-overlapping VMA.
            let raw = unsafe { mmap(ptr::null_mut(), len, prot, MapFlags::SHARED, fd, offset) }
                .map_err(io::Error::from)?;
            let ptr =
                NonNull::new(raw).ok_or_else(|| io::Error::other("mmap returned null pointer"))?;
            Ok(Self { ptr, len })
        }

        pub fn as_ptr(&self) -> *mut c_void {
            self.ptr.as_ptr()
        }

        pub fn as_u8_ptr(&self) -> *mut u8 {
            self.ptr.as_ptr().cast::<u8>()
        }

        pub fn len(&self) -> usize {
            self.len
        }

        pub fn is_empty(&self) -> bool {
            self.len == 0
        }
    }

    impl Drop for RawMmap {
        fn drop(&mut self) {
            // SAFETY: `self.ptr` and `self.len` came from `rustix::mm::mmap` in `map_shared` and
            // are unmapped exactly once here.
            let _ = unsafe { munmap(self.ptr.as_ptr(), self.len) };
        }
    }
}

#[cfg(target_os = "linux")]
pub use linux::{RawMmap, fd_inode_id, ioctl_retry};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fourcc_matches_standard_drm_codes() {
        assert_eq!(DRM_FORMAT_ABGR8888, 0x3432_4241);
        assert_eq!(DRM_FORMAT_NV12, 0x3231_564e);
        assert_eq!(DRM_FORMAT_MOD_LINEAR, 0);
    }
}
