//! Linux/Android `sync_file` FD inspection/merging (bindgen `<linux/sync_file.h>` on Android)
//! and shared EINTR-safe `poll(2)` waiting helpers.

use std::ffi::c_int;
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::time::{Duration, Instant};

#[cfg(target_os = "android")]
mod android_ioctl {
    use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};

    #[allow(
        non_camel_case_types,
        non_snake_case,
        non_upper_case_globals,
        dead_code,
        clippy::all,
        reason = "bindgen output from NDK <linux/sync_file.h>"
    )]
    mod sys {
        include!(concat!(env!("OUT_DIR"), "/sync_file_sys.rs"));
    }

    /// Returns `true` iff `fd` is a real Linux kernel `sync_file` descriptor (`SYNC_IOC_FILE_INFO`).
    pub fn is_sync_file_fd(fd: BorrowedFd<'_>) -> bool {
        let mut info = sys::sync_file_info::default();
        // SAFETY: `fd` is a valid open descriptor and `info` matches Linux `struct sync_file_info`.
        unsafe {
            libc::ioctl(
                fd.as_raw_fd(),
                sys::ASL_SYNC_IOC_FILE_INFO as libc::Ioctl,
                &mut info,
            ) == 0
        }
    }

    /// Merges two Linux `sync_file` FDs via `SYNC_IOC_MERGE`, returning `None` if either FD is not
    /// a `sync_file` or the kernel rejects the merge.
    pub fn merge_sync_file_fds(
        first: BorrowedFd<'_>,
        second: BorrowedFd<'_>,
        label: &[u8],
    ) -> Option<OwnedFd> {
        let mut data = sys::sync_merge_data {
            fd2: second.as_raw_fd(),
            fence: -1,
            ..Default::default()
        };
        let copy_len = label.len().min(data.name.len().saturating_sub(1));
        for (dst, &src) in data.name.iter_mut().zip(&label[..copy_len]) {
            *dst = src as libc::c_char;
        }
        // SAFETY: `first` and `second` are valid open FDs and `data` matches Linux `struct sync_merge_data`.
        let rc = unsafe {
            libc::ioctl(
                first.as_raw_fd(),
                sys::ASL_SYNC_IOC_MERGE as libc::Ioctl,
                &mut data,
            )
        };
        if rc == 0 && data.fence >= 0 {
            // SAFETY: `SYNC_IOC_MERGE` created a new owned file descriptor in `data.fence`.
            Some(unsafe { OwnedFd::from_raw_fd(data.fence) })
        } else {
            None
        }
    }
}

#[cfg(target_os = "android")]
pub use android_ioctl::{is_sync_file_fd, merge_sync_file_fds};

/// Polls `fd` for `events`, retrying across `EINTR`.
///
/// When `deadline` is `Some`, waits up to `deadline`; when `None`, passes `no_deadline_timeout_ms`
/// directly to `poll(2)` (`0` for non-blocking, `< 0` for indefinite). Returns `Ok(Some(revents))`
/// when `poll` reports readiness, `Ok(None)` on timeout, or `Err(EBADF)` on `POLLNVAL`.
pub fn poll_fd_revents(
    fd: BorrowedFd<'_>,
    events: libc::c_short,
    deadline: Option<Instant>,
    no_deadline_timeout_ms: c_int,
) -> io::Result<Option<libc::c_short>> {
    let raw = fd.as_raw_fd();
    loop {
        let timeout_ms = match deadline {
            Some(dl) => match dl.checked_duration_since(Instant::now()) {
                Some(rem) if rem.is_zero() => 0,
                Some(rem) => rem.as_millis().clamp(1, i32::MAX as u128) as c_int,
                None => return Ok(None),
            },
            None => no_deadline_timeout_ms,
        };
        let mut pfd = libc::pollfd {
            fd: raw,
            events,
            revents: 0,
        };
        // SAFETY: `pfd` is a valid stack `pollfd` with count 1.
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if rc > 0 {
            if (pfd.revents & libc::POLLNVAL) != 0 {
                return Err(io::Error::from_raw_os_error(libc::EBADF));
            }
            return Ok(Some(pfd.revents));
        }
        if rc == 0 {
            if deadline.is_none() {
                return Ok(None);
            }
            continue;
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(err);
    }
}

/// Waits up to `timeout` for a fence/readiness FD to signal (`POLLIN`), returning a descriptive
/// error on timeout, `POLLNVAL`, or OS error.
pub fn wait_fd_timeout(fd: BorrowedFd<'_>, timeout: Duration) -> Result<(), String> {
    let raw = fd.as_raw_fd();
    match poll_fd_revents(fd, libc::POLLIN, Some(Instant::now() + timeout), 0) {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err(format!(
            "timed out waiting for fence fd {raw} ({}ms)",
            timeout.as_millis()
        )),
        Err(err) => Err(format!("poll(fence fd {raw}) failed: {err}")),
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::{AsFd, FromRawFd, OwnedFd};
    use std::time::Duration;

    use super::{poll_fd_revents, wait_fd_timeout};

    fn make_pipe() -> (OwnedFd, OwnedFd) {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: `fds` is valid 2-int stack storage for `pipe(2)`.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: Both descriptors are newly created open pipe FDs.
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
    }

    #[test]
    fn poll_fd_revents_and_wait_fd_timeout_observe_timeout_and_signal() {
        let (r, w) = make_pipe();
        assert_eq!(
            poll_fd_revents(r.as_fd(), libc::POLLIN, None, 0).expect("non-blocking poll"),
            None
        );
        assert!(wait_fd_timeout(r.as_fd(), Duration::from_millis(15)).is_err());

        let byte = 1u8;
        // SAFETY: `w` is a live pipe write end and `&byte` is a 1-byte readable buffer.
        assert_eq!(
            unsafe {
                libc::write(
                    std::os::fd::AsRawFd::as_raw_fd(&w),
                    (&raw const byte).cast(),
                    1,
                )
            },
            1
        );
        assert!(wait_fd_timeout(r.as_fd(), Duration::from_millis(100)).is_ok());
        assert!(
            poll_fd_revents(r.as_fd(), libc::POLLIN, None, 0)
                .expect("ready poll")
                .is_some_and(|rev| (rev & libc::POLLIN) != 0)
        );
    }
}
