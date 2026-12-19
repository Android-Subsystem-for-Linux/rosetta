//! Shared peer-to-peer D-Bus server runtime, `dev.asl.Error.<ERRNO>` mapping,
//! and optional Unix FD passing helpers for ASL host services.

mod errno;
mod server;

#[cfg(test)]
mod tests;

pub use errno::{
    ERROR_PREFIX, Errno, ErrnoError, Result, dbus_err_to_errno, errno_to_dbus, errno_with_msg,
    io_err_to_dbus, opt_fd_to_vec, resolve_indexed_fd, vec_to_opt_fd,
};
pub use server::{AuthMode, ClientHandler, P2pDbusServer};
