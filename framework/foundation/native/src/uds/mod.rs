//! Native Linux/Android `AF_UNIX` stream socket and listener backing `UnixSocket` and
//! `UnixServerSocket`.

#![allow(unsafe_code)]

mod listener;
mod socket;

#[cfg(test)]
mod tests;

#[cfg(test)]
use std::os::fd::FromRawFd;
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};
use std::time::{Duration, Instant};

use rustix::io::Errno;
use rustix::net::SocketAddrUnix;
use thiserror::Error;

pub use listener::NativeUnixServerSocket;
pub use socket::NativeUnixSocket;

pub(crate) const MAX_ADDR_BYTES: usize = 107;
pub(crate) const MAX_ANCILLARY_FDS: usize = 16;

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
        NativeUnixNamespace::Filesystem => {
            if addr.name.as_bytes().contains(&0) {
                return Err(UnixSocketError::InvalidArgument {
                    detail: "filesystem AF_UNIX address must not contain NUL".into(),
                });
            }
            if addr.name.len() > MAX_ADDR_BYTES {
                return Err(UnixSocketError::InvalidArgument {
                    detail: format!(
                        "AF_UNIX filesystem path length {} exceeds {MAX_ADDR_BYTES}",
                        addr.name.len()
                    ),
                });
            }
            SocketAddrUnix::new(addr.name.as_bytes()).map_err(|e| {
                UnixSocketError::InvalidArgument {
                    detail: format!("invalid filesystem address '{}': {e}", addr.name),
                }
            })
        }
        NativeUnixNamespace::Reserved => {
            if addr.name.as_bytes().contains(&0) {
                return Err(UnixSocketError::InvalidArgument {
                    detail: "reserved AF_UNIX address must not contain NUL".into(),
                });
            }
            let full = format!("/dev/socket/{}", addr.name);
            if full.len() > MAX_ADDR_BYTES {
                return Err(UnixSocketError::InvalidArgument {
                    detail: format!(
                        "AF_UNIX reserved path length {} exceeds {MAX_ADDR_BYTES}",
                        full.len()
                    ),
                });
            }
            SocketAddrUnix::new(full.as_bytes()).map_err(|e| UnixSocketError::InvalidArgument {
                detail: format!("invalid reserved address '{full}': {e}"),
            })
        }
    }
}

pub(crate) fn deadline_from_ms(timeout_ms: u32) -> Option<Instant> {
    if timeout_ms == 0 {
        None
    } else {
        Some(Instant::now() + Duration::from_millis(u64::from(timeout_ms)))
    }
}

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
pub(crate) fn adopt_test_fd(raw_fd: i32) -> OwnedFd {
    // SAFETY: Used in unit tests to wrap freshly returned `OwnedFd::into_raw_fd` values.
    unsafe { OwnedFd::from_raw_fd(raw_fd) }
}
