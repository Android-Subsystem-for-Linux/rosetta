//! Non-blocking `AF_UNIX` `SOCK_STREAM` listener with `eventfd` wakeup and `SO_PEERCRED` UID
//! filtering.

use std::os::fd::{AsFd, IntoRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use rustix::event::PollFlags;
use rustix::io::Errno;
use rustix::net::{
    AddressFamily, SocketFlags, SocketType, accept_with, bind, listen, socket_with, sockopt,
};
use rustix::process::getuid;

use crate::wake::{WaitOutcome, WakeEvent};

use super::{
    NativeUnixAddress, NativeUnixSocket, UnixSocketError, deadline_from_ms, encode_unix_addr,
};

const DEFAULT_BACKLOG: i32 = 50;

#[derive(uniffi::Object)]
pub struct NativeUnixServerSocket {
    fd: RwLock<Option<OwnedFd>>,
    accept_mu: Mutex<()>,
    wake: WakeEvent,
    closed: AtomicBool,
}

#[uniffi::export]
impl NativeUnixServerSocket {
    #[uniffi::constructor]
    #[expect(
        clippy::needless_pass_by_value,
        reason = "UniFFI record parameters cross FFI by value"
    )]
    pub fn bind_and_listen(
        address: NativeUnixAddress,
        backlog: i32,
        receive_buffer_size: Option<u32>,
        reuse_address: bool,
    ) -> Result<Arc<Self>, UnixSocketError> {
        let addr = encode_unix_addr(&address)?;
        let fd = socket_with(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
            None,
        )
        .map_err(|e| UnixSocketError::from_errno("socket(AF_UNIX)", e))?;
        if let Some(size) = receive_buffer_size {
            if size == 0 {
                return Err(UnixSocketError::InvalidArgument {
                    detail: "receive buffer size must be positive".into(),
                });
            }
            sockopt::set_socket_recv_buffer_size(&fd, size as usize)
                .map_err(|e| UnixSocketError::from_errno("setsockopt(SO_RCVBUF)", e))?;
        }
        if reuse_address {
            sockopt::set_socket_reuseaddr(&fd, true)
                .map_err(|e| UnixSocketError::from_errno("setsockopt(SO_REUSEADDR)", e))?;
        }
        bind(&fd, &addr).map_err(|e| UnixSocketError::from_errno("bind", e))?;
        let effective = if backlog <= 0 {
            DEFAULT_BACKLOG
        } else {
            backlog
        };
        listen(&fd, effective).map_err(|e| UnixSocketError::from_errno("listen", e))?;
        let wake = WakeEvent::new().map_err(|e| UnixSocketError::from_errno("eventfd", e))?;
        Ok(Arc::new(Self {
            fd: RwLock::new(Some(fd)),
            accept_mu: Mutex::new(()),
            wake,
            closed: AtomicBool::new(false),
        }))
    }

    /// Accepts one connection, verifying `SO_PEERCRED.uid == getuid()` when `require_same_uid` is
    /// true. Unblocks immediately with `UnixSocketError::Closed` when `close()` is invoked.
    pub fn accept(
        &self,
        timeout_ms: u32,
        require_same_uid: bool,
        receive_buffer_size: Option<u32>,
    ) -> Result<Arc<NativeUnixSocket>, UnixSocketError> {
        let _accept_guard = self
            .accept_mu
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fd_guard = self.borrow_fd()?;
        let result = self.accept_with_guard(
            &fd_guard,
            deadline_from_ms(timeout_ms),
            require_same_uid,
            receive_buffer_size,
        );
        drop(fd_guard);
        self.reap_if_closed();
        result
    }

    pub fn set_receive_buffer_size(&self, size: u32) -> Result<(), UnixSocketError> {
        if size == 0 {
            return Err(UnixSocketError::InvalidArgument {
                detail: "receive buffer size must be positive".into(),
            });
        }
        let guard = self.borrow_fd()?;
        let fd = guard.as_ref().ok_or(UnixSocketError::Closed)?;
        sockopt::set_socket_recv_buffer_size(fd, size as usize)
            .map_err(|e| UnixSocketError::from_errno("setsockopt(SO_RCVBUF)", e))
    }

    pub fn get_receive_buffer_size(&self) -> Result<u32, UnixSocketError> {
        let guard = self.borrow_fd()?;
        let fd = guard.as_ref().ok_or(UnixSocketError::Closed)?;
        let size = sockopt::socket_recv_buffer_size(fd)
            .map_err(|e| UnixSocketError::from_errno("getsockopt(SO_RCVBUF)", e))?;
        Ok(size.min(u32::MAX as usize) as u32)
    }

    pub fn set_reuse_address(&self, on: bool) -> Result<(), UnixSocketError> {
        let guard = self.borrow_fd()?;
        let fd = guard.as_ref().ok_or(UnixSocketError::Closed)?;
        sockopt::set_socket_reuseaddr(fd, on)
            .map_err(|e| UnixSocketError::from_errno("setsockopt(SO_REUSEADDR)", e))
    }

    pub fn dup_fd(&self) -> Result<i32, UnixSocketError> {
        let guard = self.borrow_fd()?;
        let fd = guard.as_ref().ok_or(UnixSocketError::Closed)?;
        let dup = rustix::io::fcntl_dupfd_cloexec(fd, 0)
            .map_err(|e| UnixSocketError::from_errno("fcntl(F_DUPFD_CLOEXEC)", e))?;
        Ok(dup.into_raw_fd())
    }

    pub fn shutdown(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.wake.notify();
        self.reap_if_closed();
    }
}

impl NativeUnixServerSocket {
    fn borrow_fd(
        &self,
    ) -> Result<std::sync::RwLockReadGuard<'_, Option<OwnedFd>>, UnixSocketError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(UnixSocketError::Closed);
        }
        let guard = self
            .fd
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_none() || self.closed.load(Ordering::Acquire) {
            return Err(UnixSocketError::Closed);
        }
        Ok(guard)
    }

    fn reap_if_closed(&self) {
        if self.closed.load(Ordering::Acquire)
            && let Ok(mut guard) = self.fd.try_write()
        {
            guard.take();
        }
    }

    fn accept_with_guard(
        &self,
        guard: &Option<OwnedFd>,
        deadline: Option<std::time::Instant>,
        require_same_uid: bool,
        receive_buffer_size: Option<u32>,
    ) -> Result<Arc<NativeUnixSocket>, UnixSocketError> {
        let fd = guard.as_ref().ok_or(UnixSocketError::Closed)?;
        let expected_uid = getuid();
        loop {
            if self.closed.load(Ordering::Acquire) {
                return Err(UnixSocketError::Closed);
            }
            match accept_with(fd, SocketFlags::CLOEXEC | SocketFlags::NONBLOCK) {
                Ok(client_fd) => {
                    if self.closed.load(Ordering::Acquire) {
                        return Err(UnixSocketError::Closed);
                    }
                    if require_same_uid {
                        let trusted = sockopt::socket_peercred(&client_fd)
                            .is_ok_and(|cred| cred.uid == expected_uid);
                        if !trusted {
                            continue;
                        }
                    }
                    if let Some(size) = receive_buffer_size {
                        let _ = sockopt::set_socket_recv_buffer_size(&client_fd, size as usize);
                    }
                    return NativeUnixSocket::from_owned_fd(client_fd);
                }
                Err(Errno::INTR | Errno::CONNABORTED) => {}
                Err(Errno::AGAIN) => {
                    match self
                        .wake
                        .wait_fd(fd.as_fd(), PollFlags::IN, deadline, &self.closed)
                        .map_err(|e| UnixSocketError::from_errno("poll(accept)", e))?
                    {
                        WaitOutcome::Woken => return Err(UnixSocketError::Closed),
                        WaitOutcome::TimedOut => {
                            return Err(UnixSocketError::Timeout {
                                detail: "accept timed out".into(),
                            });
                        }
                        WaitOutcome::Ready(revents) => {
                            if revents.contains(PollFlags::NVAL) {
                                return Err(UnixSocketError::Closed);
                            }
                        }
                    }
                }
                Err(err) => {
                    if self.closed.load(Ordering::Acquire) {
                        return Err(UnixSocketError::Closed);
                    }
                    return Err(UnixSocketError::from_errno("accept4", err));
                }
            }
        }
    }
}
