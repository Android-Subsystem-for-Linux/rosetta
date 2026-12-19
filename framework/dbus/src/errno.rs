//! Unified Linux errno <-> D-Bus error (`dev.asl.Error.<ERRNO_NAME>`) mapping
//! backed by `syscalls::Errno`, plus optional FD passing helpers.

use std::{collections::HashMap, fmt, os::fd::OwnedFd, sync::OnceLock};

pub use syscalls::Errno;
use zbus::{
    DBusError, Message, OwnedFd as ZbusOwnedFd,
    message::Header,
    names::{ErrorName, OwnedErrorName},
};

/// D-Bus error name prefix shared across all ASL P2P D-Bus services.
pub const ERROR_PREFIX: &str = "dev.asl.Error.";

/// D-Bus method error carrying a `dev.asl.Error.<ERRNO_NAME>` wire name and diagnostic detail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErrnoError {
    name: OwnedErrorName,
    errno: Errno,
    message: String,
}

/// Convenience result alias for `#[zbus::interface]` methods returning [`ErrnoError`].
pub type Result<T> = std::result::Result<T, ErrnoError>;

impl ErrnoError {
    pub fn new(errno: Errno, message: impl Into<String>) -> Self {
        let code = errno.into_raw().unsigned_abs().min(i32::MAX as u32) as i32;
        let normalized = if code == 0 {
            Errno::EIO
        } else {
            Errno::new(code)
        };
        let full = match normalized.name() {
            Some(sym) => format!("{ERROR_PREFIX}{sym}"),
            None => format!("{ERROR_PREFIX}E{}", normalized.into_raw()),
        };
        let name = OwnedErrorName::try_from(full)
            .unwrap_or_else(|_| ErrorName::from_static_str_unchecked("dev.asl.Error.EIO").into());
        Self {
            name,
            errno: normalized,
            message: message.into(),
        }
    }

    pub fn from_raw(code: i32, message: impl Into<String>) -> Self {
        Self::new(Errno::new(code), message)
    }

    pub fn errno(&self) -> Errno {
        self.errno
    }

    pub fn raw_errno(&self) -> i32 {
        self.errno.into_raw()
    }

    pub fn error_name(&self) -> &str {
        self.name.as_str()
    }
}

impl fmt::Display for ErrnoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.name, self.message)
    }
}

impl std::error::Error for ErrnoError {}

impl From<Errno> for ErrnoError {
    fn from(errno: Errno) -> Self {
        errno_to_dbus(errno)
    }
}

impl From<zbus::Error> for ErrnoError {
    fn from(err: zbus::Error) -> Self {
        if let Some(errno) = dbus_err_to_errno(&err) {
            return Self::new(errno, err.to_string());
        }
        Self::new(Errno::EIO, err.to_string())
    }
}

impl DBusError for ErrnoError {
    fn create_reply(&self, msg: &Header<'_>) -> zbus::Result<Message> {
        Message::error(msg, self.name()).build(&(self.message.as_str(),))
    }

    fn name(&self) -> ErrorName<'_> {
        self.name.as_ref()
    }

    fn description(&self) -> Option<&str> {
        Some(&self.message)
    }
}

/// Converts a Linux [`Errno`] into `dev.asl.Error.<ERRNO_NAME>`.
pub fn errno_to_dbus(errno: Errno) -> ErrnoError {
    let label = errno.name().unwrap_or("ERRNO");
    ErrnoError::new(errno, format!("{label} ({})", errno.into_raw()))
}

/// Converts a Linux [`Errno`] with diagnostic context into `dev.asl.Error.<ERRNO_NAME>`.
pub fn errno_with_msg(errno: Errno, msg: impl Into<String>) -> ErrnoError {
    ErrnoError::new(errno, msg)
}

/// Converts a [`std::io::Error`] into a portable Linux `dev.asl.Error.<ERRNO_NAME>`.
pub fn io_err_to_dbus(err: &std::io::Error) -> ErrnoError {
    use std::io::ErrorKind;
    let errno = match err.kind() {
        ErrorKind::NotConnected | ErrorKind::NotFound => Errno::ENOENT,
        ErrorKind::BrokenPipe | ErrorKind::ConnectionReset => Errno::EPIPE,
        ErrorKind::PermissionDenied => Errno::EACCES,
        ErrorKind::InvalidInput | ErrorKind::InvalidData => Errno::EINVAL,
        ErrorKind::OutOfMemory => Errno::ENOMEM,
        ErrorKind::AlreadyExists => Errno::EBUSY,
        ErrorKind::WouldBlock => Errno::EAGAIN,
        ErrorKind::TimedOut => Errno::ETIMEDOUT,
        ErrorKind::Unsupported => Errno::EOPNOTSUPP,
        _ => Errno::EIO,
    };
    ErrnoError::new(errno, err.to_string())
}

/// Parses a `dev.asl.Error.<ERRNO_NAME>` reply from `zbus::Error` back to a Linux [`Errno`].
pub fn dbus_err_to_errno(err: &zbus::Error) -> Option<Errno> {
    let zbus::Error::MethodError(name, _, _) = err else {
        return None;
    };
    let suffix = name.as_str().strip_prefix(ERROR_PREFIX)?;
    if let Some(&errno) = name_to_errno_map().get(suffix) {
        return Some(errno);
    }
    suffix
        .strip_prefix('E')
        .and_then(|digits| digits.parse::<i32>().ok())
        .filter(|&code| code > 0)
        .map(Errno::new)
}

fn name_to_errno_map() -> &'static HashMap<&'static str, Errno> {
    static MAP: OnceLock<HashMap<&'static str, Errno>> = OnceLock::new();
    MAP.get_or_init(|| {
        (1..=255)
            .filter_map(|n| {
                let e = Errno::new(n);
                e.name().map(|sym| (sym, e))
            })
            .collect()
    })
}

/// Encodes a single optional FD using the workspace convention (`Vec<OwnedFd>` of length 0 or 1).
pub fn opt_fd_to_vec(fd: Option<OwnedFd>) -> Vec<ZbusOwnedFd> {
    fd.into_iter().map(ZbusOwnedFd::from).collect()
}

/// Decodes a single optional FD from the workspace `Vec<OwnedFd>` (0 or 1 element) convention.
pub fn vec_to_opt_fd(mut fds: Vec<ZbusOwnedFd>) -> Result<Option<OwnedFd>> {
    if fds.len() > 1 {
        return Err(errno_with_msg(
            Errno::EINVAL,
            format!("expected at most 1 optional fd, got {}", fds.len()),
        ));
    }
    Ok(fds.pop().map(OwnedFd::from))
}

/// Extracts an optional FD referenced by `idx` (`-1` = none, `>= 0` = index into `fds`).
/// Consumes the slot so each FD is owned by at most one consumer.
pub fn resolve_indexed_fd(fds: &mut [Option<OwnedFd>], idx: i32) -> Result<Option<OwnedFd>> {
    if idx < 0 {
        return Ok(None);
    }
    let len = fds.len();
    let slot = usize::try_from(idx)
        .ok()
        .and_then(|i| fds.get_mut(i))
        .ok_or_else(|| {
            errno_with_msg(
                Errno::EINVAL,
                format!("fd index {idx} out of range (len={len})"),
            )
        })?;
    slot.take().map(Some).ok_or_else(|| {
        errno_with_msg(
            Errno::EINVAL,
            format!("fd index {idx} referenced more than once"),
        )
    })
}
