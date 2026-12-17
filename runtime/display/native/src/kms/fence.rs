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
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::fd::{AsRawFd, FromRawFd};
        // _IOWR('>', 3, struct sync_merge_data) — struct sync_merge_data is 48 bytes on Linux.
        const SYNC_IOC_MERGE: libc::Ioctl = 0xC030_3E03u32 as libc::Ioctl;
        #[repr(C)]
        struct SyncMergeData {
            name: [u8; 32],
            fd2: i32,
            fence: i32,
            flags: u32,
            pad: u32,
        }
        const _: () = assert!(std::mem::size_of::<SyncMergeData>() == 48);

        let mut name = [0u8; 32];
        name[..9].copy_from_slice(b"asl-video");
        let mut data = SyncMergeData {
            name,
            fd2: second.as_raw_fd(),
            fence: -1,
            flags: 0,
            pad: 0,
        };
        // SAFETY: `first` and `second` are valid open FDs and `data` matches Linux UAPI
        // `struct sync_merge_data`.
        let rc = unsafe { libc::ioctl(first.as_raw_fd(), SYNC_IOC_MERGE, &mut data) };
        if rc == 0 && data.fence >= 0 {
            // SAFETY: `SYNC_IOC_MERGE` created a new owned file descriptor in `data.fence`.
            return unsafe { OwnedFd::from_raw_fd(data.fence) };
        }
    }
    wait_fd_bounded(first.as_fd(), Duration::from_millis(2_000));
    second
}

fn wait_fd_bounded(fd: BorrowedFd<'_>, timeout: Duration) {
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
    use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::Duration;

    use rustix::event::{PollFd, PollFlags, Timespec, poll};

    use super::merge_sync_fds;

    fn make_pipe() -> (OwnedFd, OwnedFd) {
        let mut fds = [-1 as libc::c_int; 2];
        // SAFETY: `fds` is a valid 2-element array for `pipe`.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: Both descriptors are newly created by `pipe`.
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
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
        assert!(!crate::syncobj_registry::poll_fd_ready(merged.as_fd()));
    }
}
