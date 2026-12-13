//! Host acquire-fence classification and non-destructive async waiting.
//!
//! Only verified Linux kernel `sync_file` FDs (`SYNC_IOC_FILE_INFO`) may be passed to
//! `ASurfaceTransaction_setBuffer` or `eglCreateSyncKHR(EGL_SYNC_NATIVE_FENCE_ANDROID)`.
//! Simulated `eventfd` fences exported from Sentry's `virtgpu` `HostFence` are awaited
//! asynchronously via Tokio `AsyncFd` without ever calling `read()` (which would clear the
//! shared eventfd counter observed by Sentry).

use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use log::warn;
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;

use crate::syncobj_registry::poll_fd_ready;

pub enum AcquireFence {
    SyncFile(OwnedFd),
    WaitFd(OwnedFd),
}

pub fn classify_acquire_fence(fd: OwnedFd) -> AcquireFence {
    if is_sync_file_fd(fd.as_fd()) {
        AcquireFence::SyncFile(fd)
    } else {
        AcquireFence::WaitFd(fd)
    }
}

/// Returns `true` iff `fd` is a real Linux kernel `sync_file` FD (`SYNC_IOC_FILE_INFO`),
/// safe to hand directly to Android SurfaceFlinger or EGL native fence sync.
pub fn is_sync_file_fd(fd: BorrowedFd<'_>) -> bool {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::fd::AsRawFd;
        // _IOWR('>', 4, struct sync_file_info) — struct sync_file_info is 56 bytes on 64-bit Linux.
        const SYNC_IOC_FILE_INFO: libc::Ioctl = 0xC038_3E04u32 as libc::Ioctl;
        #[repr(C)]
        struct SyncFileInfo {
            name: [u8; 32],
            status: i32,
            flags: u32,
            num_fences: u32,
            pad: u32,
            sync_fence_info: u64,
        }
        let mut info = SyncFileInfo {
            name: [0; 32],
            status: 0,
            flags: 0,
            num_fences: 0,
            pad: 0,
            sync_fence_info: 0,
        };
        // SAFETY: `fd` is a valid open descriptor and `info` matches Linux `struct sync_file_info`.
        unsafe { libc::ioctl(fd.as_raw_fd(), SYNC_IOC_FILE_INFO, &mut info) == 0 }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = fd;
        false
    }
}

/// Awaits readability (`POLLIN`) on every non-`sync_file` fence FD without reading from it.
pub async fn wait_eventfds_async(fds: Vec<OwnedFd>) {
    for fd in fds {
        if poll_fd_ready(fd.as_fd()) {
            continue;
        }
        // SAFETY: `fd` is a valid `OwnedFd` exclusively held by `AsyncFd` until dropped at the end
        // of this loop iteration; we only wait for readiness and never read/mutate its state.
        let async_fd = match unsafe { AsyncFd::register_with_interest(fd, Interest::READABLE) } {
            Ok(afd) => afd,
            Err(err) => {
                warn!("kms fence AsyncFd registration failed: {err}");
                continue;
            }
        };
        // CRITICAL: Never call `read()` on the eventfd; Sentry's `HostFence` shares this open file
        // description and checks its non-zero counter in `isSignaled()`. Dropping `guard` + `async_fd`
        // closes our duplicate cleanly once signaled.
        let _ = async_fd.readable().await;
    }
}
