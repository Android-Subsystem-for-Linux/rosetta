//! Linux/Android `sync_file` fence merging (`SYNC_IOC_MERGE`), inspection (`SYNC_IOC_FILE_INFO`),
//! and bounded `poll` utilities.

use std::ffi::c_int;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
mod linux_ioctl {
    use std::io;
    use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};

    /// Matches `<linux/sync_file.h>` `struct sync_merge_data`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SyncMergeData {
        name: [u8; 32],
        fd2: i32,
        fence: i32,
        flags: u32,
        pad: u32,
    }

    /// Matches `<linux/sync_file.h>` `struct sync_file_info`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SyncFileInfo {
        name: [u8; 32],
        status: i32,
        flags: u32,
        num_fences: u32,
        pad: u32,
        sync_fence_info: u64,
    }

    const _: () = assert!(std::mem::size_of::<SyncMergeData>() == 48);
    const _: () = assert!(std::mem::size_of::<SyncFileInfo>() == 56);

    const SYNC_IOC_MAGIC: u32 = b'>' as u32;
    const IOC_RW: u32 = 3;
    const SYNC_IOC_MERGE: u32 = (IOC_RW << 30)
        | ((std::mem::size_of::<SyncMergeData>() as u32) << 16)
        | (SYNC_IOC_MAGIC << 8)
        | 3;
    const SYNC_IOC_FILE_INFO: u32 = (IOC_RW << 30)
        | ((std::mem::size_of::<SyncFileInfo>() as u32) << 16)
        | (SYNC_IOC_MAGIC << 8)
        | 4;

    pub(super) fn is_sync_file_fd_impl(fd: BorrowedFd<'_>) -> bool {
        let mut info = SyncFileInfo {
            name: [0; 32],
            status: 0,
            flags: 0,
            num_fences: 0,
            pad: 0,
            sync_fence_info: 0,
        };
        // SAFETY: `fd` is a valid open descriptor and `info` matches Linux `struct sync_file_info`.
        unsafe { libc::ioctl(fd.as_raw_fd(), SYNC_IOC_FILE_INFO as libc::Ioctl, &mut info) == 0 }
    }

    pub(super) fn sync_merge_impl(
        name: &str,
        fd_a: BorrowedFd<'_>,
        fd_b: BorrowedFd<'_>,
    ) -> io::Result<OwnedFd> {
        let mut data = SyncMergeData {
            name: [0; 32],
            fd2: fd_b.as_raw_fd(),
            fence: -1,
            flags: 0,
            pad: 0,
        };
        let bytes = name.as_bytes();
        let copy_len = bytes.len().min(data.name.len() - 1);
        data.name[..copy_len].copy_from_slice(&bytes[..copy_len]);
        // SAFETY: `fd_a` and `fd_b` are valid open FDs and `data` matches Linux `struct sync_merge_data`.
        let rc = unsafe { libc::ioctl(fd_a.as_raw_fd(), SYNC_IOC_MERGE as libc::Ioctl, &mut data) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        if data.fence < 0 {
            return Err(io::Error::other(format!(
                "SYNC_IOC_MERGE succeeded with invalid fence fd {}",
                data.fence
            )));
        }
        // SAFETY: `SYNC_IOC_MERGE` created a new owned file descriptor in `data.fence`.
        Ok(unsafe { OwnedFd::from_raw_fd(data.fence) })
    }
}

/// Returns `true` iff `fd` is a Linux kernel `sync_file` descriptor (`SYNC_IOC_FILE_INFO`).
pub fn is_sync_file_fd(fd: BorrowedFd<'_>) -> bool {
    #[cfg(target_os = "android")]
    {
        asl_ndk_compat::sync_file::is_sync_file_fd(fd)
    }
    #[cfg(target_os = "linux")]
    {
        linux_ioctl::is_sync_file_fd_impl(fd)
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = fd;
        false
    }
}

/// Merges two Linux `sync_file` FDs via `SYNC_IOC_MERGE` (`_IOWR('>', 3, SyncMergeData)`),
/// returning a new `OwnedFd` that signals only once both `fd_a` and `fd_b` have signaled.
pub fn sync_merge(name: &str, fd_a: BorrowedFd<'_>, fd_b: BorrowedFd<'_>) -> io::Result<OwnedFd> {
    #[cfg(target_os = "android")]
    {
        asl_ndk_compat::sync_file::merge_sync_file_fds(fd_a, fd_b, name.as_bytes())
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EINVAL))
    }
    #[cfg(target_os = "linux")]
    {
        linux_ioctl::sync_merge_impl(name, fd_a, fd_b)
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = (name, fd_a, fd_b);
        Err(io::Error::from_raw_os_error(libc::ENOTSUP))
    }
}

use rustix::event::{PollFd, PollFlags, Timespec, poll};

/// Polls `fd` for `events`, retrying across `EINTR`.
///
/// When `deadline` is `Some`, waits up to `deadline`; when `None`, passes `no_deadline_timeout_ms`
/// directly to `poll(2)` (`0` for non-blocking, `< 0` for indefinite). Returns `Ok(Some(revents))`
/// when `poll` reports readiness, `Ok(None)` on timeout, or `Err(EBADF)` on `POLLNVAL`.
pub(crate) fn poll_fd_revents(
    fd: BorrowedFd<'_>,
    events: libc::c_short,
    deadline: Option<Instant>,
    no_deadline_timeout_ms: c_int,
) -> io::Result<Option<libc::c_short>> {
    let poll_flags = PollFlags::from_bits_retain(events as _);
    loop {
        let timeout: Option<Timespec> = match deadline {
            Some(dl) => match dl.checked_duration_since(Instant::now()) {
                Some(rem) => Some(Timespec {
                    tv_sec: rem.as_secs().min(i64::MAX as u64) as i64,
                    tv_nsec: rem.subsec_nanos() as i64,
                }),
                None => return Ok(None),
            },
            None if no_deadline_timeout_ms >= 0 => {
                let d = Duration::from_millis(no_deadline_timeout_ms as u64);
                Some(Timespec {
                    tv_sec: d.as_secs().min(i64::MAX as u64) as i64,
                    tv_nsec: d.subsec_nanos() as i64,
                })
            }
            None => None,
        };
        let mut pfds = [PollFd::new(&fd, poll_flags)];
        match poll(&mut pfds, timeout.as_ref()) {
            Ok(0) => {
                if deadline.is_none() {
                    return Ok(None);
                }
            }
            Ok(_) => {
                let revents = pfds[0].revents();
                if revents.contains(PollFlags::NVAL) {
                    return Err(io::Error::from_raw_os_error(libc::EBADF));
                }
                return Ok(Some(revents.bits() as libc::c_short));
            }
            Err(rustix::io::Errno::INTR) => {}
            Err(err) => return Err(io::Error::from(err)),
        }
    }
}

/// Polls `fd` for `events` until `deadline`, returning `ErrorKind::TimedOut` with `timeout_msg`
/// once `deadline` elapses.
pub(crate) fn poll_fd_deadline(
    fd: BorrowedFd<'_>,
    events: libc::c_short,
    deadline: Instant,
    timeout_msg: &str,
) -> io::Result<()> {
    match poll_fd_revents(fd, events, Some(deadline), 0)? {
        Some(_) => Ok(()),
        None => Err(io::Error::new(io::ErrorKind::TimedOut, timeout_msg)),
    }
}

/// Polls a fence FD for readiness (`POLLIN | POLLERR | POLLHUP`).
///
/// - `timeout_ms == 0`: non-blocking readiness check.
/// - `timeout_ms > 0`: bounded wait up to `timeout_ms` milliseconds, retrying across `EINTR`.
/// - `timeout_ms < 0`: wait indefinitely, retrying across `EINTR`.
///
/// Returns `Ok(true)` if signaled, `Ok(false)` on timeout, or `Err` on `POLLNVAL` / OS error.
pub fn poll_fence(fd: BorrowedFd<'_>, timeout_ms: i32) -> io::Result<bool> {
    let deadline =
        (timeout_ms > 0).then(|| Instant::now() + Duration::from_millis(timeout_ms as u64));
    Ok(poll_fd_revents(fd, libc::POLLIN, deadline, timeout_ms)?
        .is_some_and(|revents| (revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP)) != 0))
}

/// Merges a collection of fence FDs into a single `OwnedFd` via `SYNC_IOC_MERGE`, short-circuiting
/// any already-signaled FDs (`poll_fence(fd, 0)`). Returns `Ok(None)` when `fences` is empty.
pub fn merge_fences(fences: impl IntoIterator<Item = OwnedFd>) -> io::Result<Option<OwnedFd>> {
    let mut acc: Option<OwnedFd> = None;
    for next in fences {
        acc = match acc {
            None => Some(next),
            Some(cur) => {
                if poll_fence(cur.as_fd(), 0)? {
                    Some(next)
                } else if poll_fence(next.as_fd(), 0)? {
                    Some(cur)
                } else {
                    Some(sync_merge("asl-fence", cur.as_fd(), next.as_fd())?)
                }
            }
        };
    }
    Ok(acc)
}

/// Merges two fence FDs using `SYNC_IOC_MERGE` (fast-pathing already-signaled FDs); if either FD
/// is not a kernel `sync_file` or the merge fails, waits boundedly on `first` via `poll_fence`
/// before returning `second` so an unsignaled dependency is never silently dropped.
pub fn merge_fences_or_wait(first: OwnedFd, second: OwnedFd, fallback_timeout_ms: i32) -> OwnedFd {
    if poll_fence(first.as_fd(), 0).unwrap_or(false) {
        return second;
    }
    if poll_fence(second.as_fd(), 0).unwrap_or(false) {
        return first;
    }
    if let Ok(merged) = sync_merge("asl-fence", first.as_fd(), second.as_fd()) {
        return merged;
    }
    let _ = poll_fence(first.as_fd(), fallback_timeout_ms);
    second
}

/// Merges two optional fence FDs via [`merge_fences_or_wait`], returning whichever is present if
/// only one was provided.
pub fn merge_optional_fences(
    first: Option<OwnedFd>,
    second: Option<OwnedFd>,
    fallback_timeout_ms: i32,
) -> Option<OwnedFd> {
    match (first, second) {
        (Some(a), Some(b)) => Some(merge_fences_or_wait(a, b, fallback_timeout_ms)),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::{AsFd, AsRawFd};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::Duration;

    use rustix::pipe::pipe;

    use super::{merge_fences, merge_fences_or_wait, poll_fence};

    #[test]
    fn poll_fence_observes_timeout_and_signaling() {
        let (r, w) = pipe().expect("pipe");
        assert!(!poll_fence(r.as_fd(), 0).expect("non-blocking poll"));
        assert!(!poll_fence(r.as_fd(), 10).expect("short timeout poll"));
        rustix::io::write(&w, &[1u8]).expect("signal pipe");
        assert!(poll_fence(r.as_fd(), 0).expect("signaled poll"));
    }

    #[test]
    fn merge_fences_handles_empty_single_and_signaled_short_circuit() {
        assert!(merge_fences(std::iter::empty()).expect("empty").is_none());

        let (r_only, _w_only) = pipe().expect("pipe");
        let raw_only = r_only.as_raw_fd();
        let single = merge_fences([r_only]).expect("single").expect("some");
        assert_eq!(single.as_raw_fd(), raw_only);

        let (r1, w1) = pipe().expect("pipe1");
        let (r2, _w2) = pipe().expect("pipe2");
        let raw_r2 = r2.as_raw_fd();
        rustix::io::write(&w1, &[1u8]).expect("signal r1");
        let merged = merge_fences([r1, r2])
            .expect("short circuit")
            .expect("some");
        assert_eq!(merged.as_raw_fd(), raw_r2);
    }

    #[test]
    fn merge_fences_or_wait_blocks_on_unsignaled_fallback() {
        let (r1, w1) = pipe().expect("pipe1");
        let (r2, _w2) = pipe().expect("pipe2");
        let raw_r2 = r2.as_raw_fd();
        let signaled = Arc::new(AtomicBool::new(false));
        let bg = Arc::clone(&signaled);

        let h = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            bg.store(true, Ordering::Release);
            rustix::io::write(&w1, &[1u8]).expect("signal w1");
            w1
        });

        let out = merge_fences_or_wait(r1, r2, 1_000);
        assert!(signaled.load(Ordering::Acquire));
        assert_eq!(out.as_raw_fd(), raw_r2);
        let _w1 = h.join().expect("join");
    }
}
