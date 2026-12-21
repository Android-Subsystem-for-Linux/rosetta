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

fn normalize_errno(errno: Errno) -> Errno {
    let code = errno.into_raw().unsigned_abs().min(i32::MAX as u32) as i32;
    if code == 0 {
        Errno::EIO
    } else {
        Errno::new(code)
    }
}

impl ErrnoError {
    pub fn new(errno: Errno, message: impl Into<String>) -> Self {
        let normalized = normalize_errno(errno);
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
    let normalized = normalize_errno(errno);
    let label = normalized.name().unwrap_or("ERRNO");
    ErrnoError::new(normalized, format!("{label} ({})", normalized.into_raw()))
}

/// Converts a Linux [`Errno`] with diagnostic context into `dev.asl.Error.<ERRNO_NAME>`.
pub fn errno_with_msg(errno: Errno, msg: impl Into<String>) -> ErrnoError {
    ErrnoError::new(errno, msg)
}

/// Converts a [`std::io::Error`] into a portable Linux `dev.asl.Error.<ERRNO_NAME>`.
pub fn io_err_to_dbus(err: &std::io::Error) -> ErrnoError {
    if let Some(code) = err.raw_os_error().filter(|&c| c > 0) {
        return ErrnoError::new(Errno::new(code), err.to_string());
    }
    use std::io::ErrorKind;
    let errno = match err.kind() {
        ErrorKind::NotConnected | ErrorKind::NotFound => Errno::ENOENT,
        ErrorKind::BrokenPipe | ErrorKind::ConnectionReset => Errno::EPIPE,
        ErrorKind::PermissionDenied => Errno::EACCES,
        ErrorKind::InvalidInput | ErrorKind::InvalidData => Errno::EINVAL,
        ErrorKind::OutOfMemory => Errno::ENOMEM,
        ErrorKind::AlreadyExists => Errno::EEXIST,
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
        let mut map: HashMap<&'static str, Errno> = (1..=255)
            .filter_map(|n| {
                let e = Errno::new(n);
                e.name().map(|sym| (sym, e))
            })
            .collect();
        // Standard Linux POSIX aliases sharing numeric errno codes.
        map.entry("EWOULDBLOCK").or_insert(Errno::EAGAIN);
        map.entry("EDEADLOCK").or_insert(Errno::EDEADLK);
        map.entry("ENOTSUP").or_insert(Errno::EOPNOTSUPP);
        map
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errno_to_dbus_formats_positive_negative_zero_and_unknown_errnos() {
        let pos = errno_to_dbus(Errno::EBUSY);
        assert_eq!(pos.error_name(), "dev.asl.Error.EBUSY");
        assert_eq!(pos.errno(), Errno::EBUSY);
        assert_eq!(pos.description(), Some("EBUSY (16)"));

        let neg = errno_to_dbus(Errno::new(-Errno::EBUSY.into_raw()));
        assert_eq!(neg.error_name(), "dev.asl.Error.EBUSY");
        assert_eq!(neg.errno(), Errno::EBUSY);
        assert_eq!(neg.description(), Some("EBUSY (16)"));

        let zero = errno_to_dbus(Errno::new(0));
        assert_eq!(zero.error_name(), "dev.asl.Error.EIO");
        assert_eq!(zero.errno(), Errno::EIO);
        assert_eq!(zero.description(), Some("EIO (5)"));

        let unknown_neg = errno_to_dbus(Errno::new(-250));
        assert_eq!(unknown_neg.error_name(), "dev.asl.Error.E250");
        assert_eq!(unknown_neg.errno(), Errno::new(250));
        assert_eq!(unknown_neg.description(), Some("ERRNO (250)"));

        let min_i32 = errno_to_dbus(Errno::new(i32::MIN));
        assert_eq!(min_i32.errno(), Errno::new(i32::MAX));
        assert_eq!(
            min_i32.description(),
            Some(format!("ERRNO ({})", i32::MAX).as_str())
        );
    }
}
