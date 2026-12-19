//! Host acquire-fence classification and non-destructive async waiting.
//!
//! Only verified Linux kernel `sync_file` FDs (`SYNC_IOC_FILE_INFO`) may be passed to
//! `ASurfaceTransaction_setBuffer` or `eglCreateSyncKHR(EGL_SYNC_NATIVE_FENCE_ANDROID)`.
//! Simulated `eventfd` fences exported from Sentry's `virtgpu` `HostFence` are awaited
//! asynchronously via Tokio `AsyncFd` without ever calling `read()` (which would clear the
//! shared eventfd counter observed by Sentry).

use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::time::{Duration, Instant};

use log::warn;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use tokio::io::Interest;

use crate::seqpacket::register_fd;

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
    #[cfg(all(target_os = "android", feature = "android-display"))]
    {
        asl_ndk_compat::sync_file::is_sync_file_fd(fd)
    }
    #[cfg(not(all(target_os = "android", feature = "android-display")))]
    {
        let _ = fd;
        false
    }
}

/// Non-blocking `poll(0)` check for whether a fence/eventfd is already signaled.
pub fn poll_fd_ready(fd: BorrowedFd<'_>) -> bool {
    let mut pfds = [PollFd::new(&fd, PollFlags::IN)];
    let zero = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    loop {
        match poll(&mut pfds, Some(&zero)) {
            Ok(n) => {
                return n > 0
                    && pfds[0]
                        .revents()
                        .intersects(PollFlags::IN | PollFlags::ERR | PollFlags::HUP);
            }
            Err(rustix::io::Errno::INTR) => {}
            Err(_) => return false,
        }
    }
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

/// Merges two release/acquire fence FDs into a single `OwnedFd` that signals only after both
/// `first` and `second` have signaled.
///
/// Fast-paths already-signaled FDs via non-blocking `poll(0)` to avoid unnecessary `SYNC_IOC_MERGE`
/// calls and long `dma_fence_array` chains. If either FD is not a Linux `sync_file` or the merge
/// ioctl fails, waits on `first` with a bounded `poll` before returning `second` so an unsignaled
/// fence is never silently dropped.
pub fn merge_sync_fds(first: OwnedFd, second: OwnedFd) -> OwnedFd {
    if poll_fd_ready(first.as_fd()) {
        return second;
    }
    if poll_fd_ready(second.as_fd()) {
        return first;
    }
    #[cfg(all(target_os = "android", feature = "android-display"))]
    if let Some(merged) =
        asl_ndk_compat::sync_file::merge_sync_file_fds(first.as_fd(), second.as_fd(), b"asl-video")
    {
        return merged;
    }
    wait_fd_bounded(first.as_fd(), Duration::from_millis(2_000));
    second
}

/// Waits up to `timeout` for `fd` to become readable (`POLLIN`), retrying across `EINTR`.
pub fn wait_fd_bounded(fd: BorrowedFd<'_>, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return;
        };
        let mut pfds = [PollFd::new(&fd, PollFlags::IN)];
        let ts = Timespec {
            tv_sec: remaining.as_secs() as _,
            tv_nsec: remaining.subsec_nanos() as _,
        };
        if !matches!(poll(&mut pfds, Some(&ts)), Err(rustix::io::Errno::INTR)) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::{AsFd, AsRawFd, OwnedFd};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::Duration;

    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use rustix::pipe::pipe;

    use super::{merge_sync_fds, poll_fd_ready};

    fn make_pipe() -> (OwnedFd, OwnedFd) {
        pipe().expect("pipe")
    }

    fn write_end_sees_reader_closed(write_fd: &OwnedFd) -> bool {
        let mut pfds = [PollFd::new(write_fd, PollFlags::OUT)];
        let zero = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        matches!(poll(&mut pfds, Some(&zero)), Ok(n) if n > 0
            && pfds[0]
                .revents()
                .intersects(PollFlags::ERR | PollFlags::HUP))
    }

    #[test]
    fn merge_sync_fds_short_circuits_signaled_first_and_closes_it() {
        let (r1, w1) = make_pipe();
        let (r2, _w2) = make_pipe();
        let r2_raw = r2.as_raw_fd();
        rustix::io::write(&w1, &[1u8]).expect("signal first pipe");

        let merged = merge_sync_fds(r1, r2);
        assert_eq!(merged.as_raw_fd(), r2_raw);
        assert!(write_end_sees_reader_closed(&w1));
    }

    #[test]
    fn merge_sync_fds_short_circuits_signaled_second_and_closes_it() {
        let (r1, _w1) = make_pipe();
        let (r2, w2) = make_pipe();
        let r1_raw = r1.as_raw_fd();
        rustix::io::write(&w2, &[1u8]).expect("signal second pipe");

        let merged = merge_sync_fds(r1, r2);
        assert_eq!(merged.as_raw_fd(), r1_raw);
        assert!(write_end_sees_reader_closed(&w2));
    }

    #[test]
    fn merge_sync_fds_waits_for_unsignaled_first_on_fallback_without_leaking() {
        let (r1, w1) = make_pipe();
        let (r2, _w2) = make_pipe();
        let r2_raw = r2.as_raw_fd();
        let signaled = Arc::new(AtomicBool::new(false));
        let signaled_bg = Arc::clone(&signaled);

        let handle = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            signaled_bg.store(true, Ordering::Release);
            rustix::io::write(&w1, &[1u8]).expect("signal first pipe");
            w1
        });

        let merged = merge_sync_fds(r1, r2);
        assert!(
            signaled.load(Ordering::Acquire),
            "fallback must wait for unsignaled first fd"
        );
        assert_eq!(merged.as_raw_fd(), r2_raw);
        let w1 = handle.join().expect("signal thread");
        assert!(write_end_sees_reader_closed(&w1));
        assert!(!poll_fd_ready(merged.as_fd()));
    }
}
