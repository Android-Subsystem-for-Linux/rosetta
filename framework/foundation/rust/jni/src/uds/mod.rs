//! Native Linux/Android `AF_UNIX` stream socket and listener backing `UnixSocket` and
//! `UnixServerSocket`.

mod listener;
mod socket;

#[cfg(test)]
mod tests;

#[cfg(test)]
use std::os::fd::FromRawFd;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, IntoRawFd, OwnedFd};
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use asl_foundation::sync::{read_unpoison, try_write_unpoison};
use rustix::event::PollFlags;
use rustix::io::Errno;
use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType, socket_with, sockopt};
use thiserror::Error;

use crate::wake::{WaitOutcome, WakeEvent};

pub use listener::NativeUnixServerSocket;
pub use socket::NativeUnixSocket;

pub(crate) const MAX_ADDR_BYTES: usize = 107;
pub(crate) const MAX_ANCILLARY_FDS: usize = 16;
pub(crate) const MAX_PENDING_RECV_FDS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeUnixNamespace {
    Abstract,
    Filesystem,
    Reserved,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeUnixAddress {
    pub name: String,
    pub namespace: NativeUnixNamespace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct NativePeerCredentials {
    pub pid: i32,
    pub uid: u32,
    pub gid: u32,
}

#[derive(Debug, Error, uniffi::Error)]
pub enum UnixSocketError {
    #[error("Socket is closed")]
    Closed,
    #[error("Socket output is shutdown")]
    OutputShutdown,
    #[error("Socket operation timed out: {detail}")]
    Timeout { detail: String },
    #[error("Invalid argument: {detail}")]
    InvalidArgument { detail: String },
    #[error("{detail} (errno={errno})")]
    Os { errno: i32, detail: String },
}

impl UnixSocketError {
    pub(crate) fn from_errno(context: &str, errno: Errno) -> Self {
        Self::Os {
            errno: errno.raw_os_error(),
            detail: format!("{context}: {errno}"),
        }
    }
}

/// Shared non-blocking socket FD holder with `eventfd` wakeup and deterministic close-on-idle.
pub(crate) struct FdSlot {
    fd: RwLock<Option<OwnedFd>>,
    wake: WakeEvent,
    closed: AtomicBool,
}

impl FdSlot {
    pub(crate) fn new(fd: OwnedFd) -> Result<Self, UnixSocketError> {
        let wake = WakeEvent::new().map_err(|e| UnixSocketError::from_errno("eventfd", e))?;
        Ok(Self {
            fd: RwLock::new(Some(fd)),
            wake,
            closed: AtomicBool::new(false),
        })
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    pub(crate) fn close(&self) -> bool {
        if self.closed.swap(true, Ordering::AcqRel) {
            return false;
        }
        self.wake.notify();
        self.reap_if_closed();
        true
    }

    pub(crate) fn with_fd<T>(
        &self,
        f: impl FnOnce(BorrowedFd<'_>) -> Result<T, UnixSocketError>,
    ) -> Result<T, UnixSocketError> {
        if self.is_closed() {
            return Err(UnixSocketError::Closed);
        }
        let guard = read_unpoison(&self.fd);
        let result = match guard.as_ref() {
            Some(fd) if !self.is_closed() => f(fd.as_fd()),
            _ => Err(UnixSocketError::Closed),
        };
        drop(guard);
        self.reap_if_closed();
        result
    }

    pub(crate) fn wait(
        &self,
        fd: BorrowedFd<'_>,
        flags: PollFlags,
        deadline: Option<Instant>,
        op: &str,
    ) -> Result<WaitOutcome, UnixSocketError> {
        self.wake
            .wait_fd(fd, flags, deadline, &self.closed)
            .map_err(|e| UnixSocketError::from_errno(op, e))
    }

    pub(crate) fn wait_read(
        &self,
        fd: BorrowedFd<'_>,
        flags: PollFlags,
        deadline: Option<Instant>,
        read_wake: &WakeEvent,
        op: &str,
    ) -> Result<WaitOutcome, UnixSocketError> {
        self.wake
            .wait_fd_with_extra(fd, flags, deadline, &self.closed, Some(read_wake))
            .map_err(|e| UnixSocketError::from_errno(op, e))
    }

    pub(crate) fn dup_fd(&self) -> Result<i32, UnixSocketError> {
        self.with_fd(|fd| {
            let dup = rustix::io::fcntl_dupfd_cloexec(fd, 0)
                .map_err(|e| UnixSocketError::from_errno("fcntl(F_DUPFD_CLOEXEC)", e))?;
            Ok(dup.into_raw_fd())
        })
    }

    pub(crate) fn set_recv_buf(&self, size: u32) -> Result<(), UnixSocketError> {
        ensure_positive_buf("receive", size)?;
        self.with_fd(|fd| {
            sockopt::set_socket_recv_buffer_size(fd, size as usize)
                .map_err(|e| UnixSocketError::from_errno("setsockopt(SO_RCVBUF)", e))
        })
    }

    pub(crate) fn recv_buf(&self) -> Result<u32, UnixSocketError> {
        self.with_fd(|fd| {
            let size = sockopt::socket_recv_buffer_size(fd)
                .map_err(|e| UnixSocketError::from_errno("getsockopt(SO_RCVBUF)", e))?;
            Ok(size.min(u32::MAX as usize) as u32)
        })
    }

    pub(crate) fn set_reuse_addr(&self, on: bool) -> Result<(), UnixSocketError> {
        self.with_fd(|fd| {
            sockopt::set_socket_reuseaddr(fd, on)
                .map_err(|e| UnixSocketError::from_errno("setsockopt(SO_REUSEADDR)", e))
        })
    }

    fn reap_if_closed(&self) {
        if self.is_closed()
            && let Some(mut guard) = try_write_unpoison(&self.fd)
        {
            guard.take();
        }
    }
}

pub(crate) fn socket_unix_stream() -> Result<OwnedFd, UnixSocketError> {
    socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )
    .map_err(|e| UnixSocketError::from_errno("socket(AF_UNIX)", e))
}

pub(crate) fn ensure_positive_buf(kind: &str, size: u32) -> Result<(), UnixSocketError> {
    if size == 0 {
        return Err(UnixSocketError::InvalidArgument {
            detail: format!("{kind} buffer size must be positive"),
        });
    }
    Ok(())
}

pub(crate) fn encode_unix_addr(
    addr: &NativeUnixAddress,
) -> Result<SocketAddrUnix, UnixSocketError> {
    if addr.name.is_empty() {
        return Err(UnixSocketError::InvalidArgument {
            detail: "AF_UNIX address name must not be empty".into(),
        });
    }
    match addr.namespace {
        NativeUnixNamespace::Abstract => {
            let bytes = addr.name.as_bytes();
            if bytes.len() > MAX_ADDR_BYTES {
                return Err(UnixSocketError::InvalidArgument {
                    detail: format!(
                        "AF_UNIX abstract address length {} exceeds {MAX_ADDR_BYTES}",
                        bytes.len()
                    ),
                });
            }
            SocketAddrUnix::new_abstract_name(bytes).map_err(|e| UnixSocketError::InvalidArgument {
                detail: format!("invalid abstract address '{}': {e}", addr.name),
            })
        }
        NativeUnixNamespace::Filesystem => encode_path_addr("filesystem", &addr.name),
        NativeUnixNamespace::Reserved => {
            let full = format!("/dev/socket/{}", addr.name);
            encode_path_addr("reserved", &full)
        }
    }
}

fn encode_path_addr(kind: &str, path: &str) -> Result<SocketAddrUnix, UnixSocketError> {
    if path.as_bytes().contains(&0) {
        return Err(UnixSocketError::InvalidArgument {
            detail: format!("{kind} AF_UNIX address must not contain NUL"),
        });
    }
    if path.len() > MAX_ADDR_BYTES {
        return Err(UnixSocketError::InvalidArgument {
            detail: format!(
                "AF_UNIX {kind} path length {} exceeds {MAX_ADDR_BYTES}",
                path.len()
            ),
        });
    }
    SocketAddrUnix::new(path.as_bytes()).map_err(|e| UnixSocketError::InvalidArgument {
        detail: format!("invalid {kind} address '{path}': {e}"),
    })
}

pub(crate) fn deadline_from_ms(timeout_ms: u32) -> Option<Instant> {
    (timeout_ms != 0).then(|| Instant::now() + Duration::from_millis(u64::from(timeout_ms)))
}

#[allow(
    unsafe_code,
    reason = "Invoke read-only integer ioctl (FIONREAD/TIOCOUTQ) on a verified open socket fd"
)]
pub(crate) fn ioctl_int_query(
    fd: BorrowedFd<'_>,
    request: libc::c_ulong,
    label: &str,
) -> Result<u32, UnixSocketError> {
    let mut value: libc::c_int = 0;
    // SAFETY: `fd` is a valid open socket descriptor, `request` is a read-only integer ioctl
    // (`FIONREAD` or `TIOCOUTQ`), and `&mut value` points to valid writable storage of `c_int`.
    let rc = unsafe { libc::ioctl(fd.as_raw_fd(), request as _, &mut value) };
    if rc < 0 {
        let err = std::io::Error::last_os_error();
        let errno = err.raw_os_error().unwrap_or(libc::EIO);
        return Err(UnixSocketError::Os {
            errno,
            detail: format!("ioctl({label}) failed: {err}"),
        });
    }
    Ok(value.max(0) as u32)
}

#[allow(
    unsafe_code,
    reason = "Borrow raw integer FD across UniFFI boundary solely for immediate fcntl_dupfd_cloexec"
)]
pub(crate) fn dup_raw_fd_cloexec(raw_fd: i32) -> Result<OwnedFd, UnixSocketError> {
    if raw_fd < 0 {
        return Err(UnixSocketError::InvalidArgument {
            detail: format!("negative fd {raw_fd}"),
        });
    }
    // SAFETY: Caller passes a live borrowed FD owned by Java/Kotlin (`ParcelFileDescriptor`)
    // that stays open for the duration of this call; we immediately duplicate it into an `OwnedFd`.
    let borrowed = unsafe { BorrowedFd::borrow_raw(raw_fd) };
    rustix::io::fcntl_dupfd_cloexec(borrowed, 0)
        .map_err(|e| UnixSocketError::from_errno("fcntl(F_DUPFD_CLOEXEC)", e))
}

#[cfg(test)]
#[allow(
    unsafe_code,
    reason = "Re-wrap OwnedFd::into_raw_fd returned by UniFFI methods in unit tests"
)]
pub(crate) fn adopt_test_fd(raw_fd: i32) -> OwnedFd {
    // SAFETY: Used in unit tests to wrap freshly returned `OwnedFd::into_raw_fd` values.
    unsafe { OwnedFd::from_raw_fd(raw_fd) }
}
