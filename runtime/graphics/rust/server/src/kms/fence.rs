//! Host acquire-fence classification and non-destructive async waiting, delegating low-level
//! `sync_file` / `poll` primitives to [`asl_media::sync_fence`].
//!
//! Only verified Linux kernel `sync_file` FDs (`SYNC_IOC_FILE_INFO`) may be passed to
//! `ASurfaceTransaction_setBuffer` or `eglCreateSyncKHR(EGL_SYNC_NATIVE_FENCE_ANDROID)`.
//! Simulated `eventfd` fences exported from Sentry's `virtgpu` `HostFence` are awaited
//! asynchronously via Tokio `AsyncFd` without ever calling `read()` (which would clear the
//! shared eventfd counter observed by Sentry).

use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::time::Duration;

use asl_media::async_seqpacket::register_fd;
use asl_media::sync_fence::{is_sync_file_fd, poll_fence};
use log::warn;
use tokio::io::Interest;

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

/// Non-blocking `poll(0)` check for whether a fence/eventfd is already signaled.
pub fn poll_fd_ready(fd: BorrowedFd<'_>) -> bool {
    poll_fence(fd, 0).unwrap_or(false)
}

/// Waits up to `timeout` for `fd` to become readable (`POLLIN`), retrying across `EINTR`.
#[allow(dead_code, reason = "used by Android EGL shader presenter")]
pub fn wait_fd_bounded(fd: BorrowedFd<'_>, timeout: Duration) {
    let ms = timeout.as_millis().clamp(1, i32::MAX as u128) as i32;
    let _ = poll_fence(fd, ms);
}

/// Awaits readability (`POLLIN`) on every non-`sync_file` fence FD without reading from it.
pub async fn wait_eventfds_async(fds: Vec<OwnedFd>) {
    for fd in fds {
        if poll_fd_ready(fd.as_fd()) {
            continue;
        }
        let async_fd = match register_fd(fd, Interest::READABLE) {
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
