//! Shared RAII `MAP_SHARED` memory mapping and sealed `memfd` validation helpers.

use std::ffi::c_void;
use std::io;
use std::os::fd::BorrowedFd;
use std::ptr::{NonNull, null_mut};

use rustix::fs::fstat;
use rustix::mm::{MapFlags, ProtFlags, mmap, munmap};

/// Validates that `fd` is a kernel-sealed `memfd` (`F_SEAL_SHRINK | F_SEAL_GROW` on
/// Linux/Android) with an `fstat` byte size of at least `min_size`.
///
/// Returns the verified file size in bytes.
pub fn validate_sealed_memfd(fd: BorrowedFd<'_>, min_size: usize) -> io::Result<u64> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use rustix::fs::{SealFlags, fcntl_get_seals};
        let seals = fcntl_get_seals(fd).map_err(|err| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("fcntl(F_GET_SEALS) failed: {err}"),
            )
        })?;
        let required = SealFlags::SHRINK | SealFlags::GROW;
        if !seals.contains(required) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("memfd missing required seals SHRINK|GROW (got {seals:?})"),
            ));
        }
    }

    let st = fstat(fd).map_err(io::Error::from)?;
    let size = u64::try_from(st.st_size).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("memfd has negative st_size={}", st.st_size),
        )
    })?;
    if size < min_size as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("memfd too small: st_size={size} < required={min_size}"),
        ));
    }
    Ok(size)
}

/// Owned `MAP_SHARED` virtual memory mapping that calls `munmap` on `Drop`.
pub struct RawMmap {
    ptr: NonNull<c_void>,
    len: usize,
    writable: bool,
}

// SAFETY: `RawMmap` owns a process-wide kernel VMA; concurrent access synchronization is governed
// by the owning protocol (e.g. V4L2 buffer slot ownership or external lock).
unsafe impl Send for RawMmap {}
// SAFETY: Shared references expose read-only bytes or raw pointers with caller-managed ordering.
unsafe impl Sync for RawMmap {}

impl RawMmap {
    /// Maps `len` bytes of `fd` at offset 0 via `MAP_SHARED` with protection `prot`.
    ///
    /// # Safety
    /// `fd` must remain backed by at least `len` addressable bytes for the lifetime of the
    /// returned `RawMmap` (e.g. sealed with `F_SEAL_SHRINK` on Linux/Android to prevent `SIGBUS`),
    /// and any slice borrows taken from this mapping must not race with unsynchronized writes from
    /// other threads or processes.
    pub unsafe fn map_shared(fd: BorrowedFd<'_>, len: usize, prot: ProtFlags) -> io::Result<Self> {
        if len == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot mmap zero-length region",
            ));
        }
        // SAFETY: Caller upholds `fd` size and lifetime invariants; null addr chooses a fresh VMA.
        let raw = unsafe { mmap(null_mut(), len, prot, MapFlags::SHARED, fd, 0) }
            .map_err(io::Error::from)?;
        let ptr =
            NonNull::new(raw).ok_or_else(|| io::Error::other("mmap returned null pointer"))?;
        Ok(Self {
            ptr,
            len,
            writable: prot.contains(ProtFlags::WRITE),
        })
    }

    /// Validates that `fd` is sealed (`F_SEAL_SHRINK | F_SEAL_GROW` on Linux/Android) with size
    /// `>= len`, then maps `len` bytes at offset 0 via `MAP_SHARED`.
    ///
    /// # Safety
    /// Cross-process accesses to the mapped region must be externally synchronized (for example,
    /// exclusive V4L2 slot ownership while queued to the host) before calling `as_slice` or
    /// `as_mut_slice`.
    pub unsafe fn map_sealed_memfd(
        fd: BorrowedFd<'_>,
        len: usize,
        prot: ProtFlags,
    ) -> io::Result<Self> {
        validate_sealed_memfd(fd, len)?;
        // SAFETY: `validate_sealed_memfd` verified `fd` is sealed against shrink and >= `len`.
        unsafe { Self::map_shared(fd, len, prot) }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn as_ptr(&self) -> *const u8 {
        self.ptr.as_ptr().cast()
    }

    pub fn as_mut_ptr(&self) -> *mut u8 {
        self.ptr.as_ptr().cast()
    }

    /// Returns a byte slice covering the mapped region.
    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: `self.ptr` points to `self.len` readable mapped bytes for the lifetime of `&self`.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr().cast::<u8>(), self.len) }
    }

    /// Returns a mutable byte slice covering the mapped region.
    ///
    /// Panics if the mapping was not created with `ProtFlags::WRITE`.
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        assert!(self.writable, "RawMmap::as_mut_slice on read-only mapping");
        // SAFETY: `self.ptr` points to `self.len` writable mapped bytes exclusively borrowed via `&mut self`.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr().cast::<u8>(), self.len) }
    }
}

impl Drop for RawMmap {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` and `self.len` originated from `rustix::mm::mmap` in `map_shared`.
        let _ = unsafe { munmap(self.ptr.as_ptr(), self.len) };
    }
}

#[cfg(test)]
mod tests {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    mod linux_tests {
        use std::os::fd::{AsFd, OwnedFd};

        use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, ftruncate, memfd_create};
        use rustix::mm::ProtFlags;

        use super::super::{RawMmap, validate_sealed_memfd};

        fn make_memfd(size: u64, seals: Option<SealFlags>) -> OwnedFd {
            let flags = if seals.is_some() {
                MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING
            } else {
                MemfdFlags::CLOEXEC
            };
            let fd = memfd_create("asl-media-mmap", flags).expect("memfd_create");
            ftruncate(&fd, size).expect("ftruncate");
            if let Some(s) = seals {
                fcntl_add_seals(&fd, s).expect("fcntl_add_seals");
            }
            fd
        }

        #[test]
        fn validate_sealed_memfd_enforces_shrink_grow_and_size() {
            let unsealed = make_memfd(4096, None);
            assert!(validate_sealed_memfd(unsealed.as_fd(), 1024).is_err());

            let shrink_only = make_memfd(4096, Some(SealFlags::SHRINK));
            assert!(validate_sealed_memfd(shrink_only.as_fd(), 1024).is_err());

            let grow_only = make_memfd(4096, Some(SealFlags::GROW));
            assert!(validate_sealed_memfd(grow_only.as_fd(), 1024).is_err());

            let too_small = make_memfd(512, Some(SealFlags::SHRINK | SealFlags::GROW));
            assert!(validate_sealed_memfd(too_small.as_fd(), 1024).is_err());

            let valid = make_memfd(4096, Some(SealFlags::SHRINK | SealFlags::GROW));
            assert_eq!(
                validate_sealed_memfd(valid.as_fd(), 1024).expect("valid"),
                4096
            );

            // SAFETY: Single-threaded test with exclusive access to `valid`.
            let mut map = unsafe {
                RawMmap::map_sealed_memfd(valid.as_fd(), 1024, ProtFlags::READ | ProtFlags::WRITE)
            }
            .expect("map_sealed_memfd");
            assert_eq!(map.len(), 1024);
            map.as_mut_slice()[..4].copy_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
            assert_eq!(&map.as_slice()[..4], &[0xde, 0xad, 0xbe, 0xef]);
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    #[test]
    fn raw_mmap_reads_writes_and_checks_size_on_unix_host() {
        use std::os::fd::{AsFd, OwnedFd};
        use std::sync::atomic::{AtomicU64, Ordering};

        use rustix::mm::ProtFlags;

        use super::{RawMmap, validate_sealed_memfd};

        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "asl-media-mmap-test-{}-{id}.tmp",
            std::process::id()
        ));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("create temp file");
        let _ = std::fs::remove_file(&path);
        file.set_len(2048).expect("set_len");
        let fd: OwnedFd = file.into();

        assert!(validate_sealed_memfd(fd.as_fd(), 4096).is_err());
        assert_eq!(validate_sealed_memfd(fd.as_fd(), 1024).expect("size"), 2048);

        // SAFETY: Single-threaded test with exclusive access to `fd`.
        let mut map = unsafe {
            RawMmap::map_sealed_memfd(fd.as_fd(), 1024, ProtFlags::READ | ProtFlags::WRITE)
        }
        .expect("map_sealed_memfd");
        assert_eq!(map.len(), 1024);
        map.as_mut_slice()[..4].copy_from_slice(&[1, 2, 3, 4]);
        assert_eq!(&map.as_slice()[..4], &[1, 2, 3, 4]);
    }
}
