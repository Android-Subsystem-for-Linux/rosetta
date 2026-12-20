//! Non-blocking `AF_UNIX` `SOCK_STREAM` listener with `eventfd` wakeup and `SO_PEERCRED` UID
//! filtering.

use std::os::fd::BorrowedFd;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use asl_foundation::sync::lock_unpoison;
use rustix::event::PollFlags;
use rustix::io::Errno;
use rustix::net::{SocketFlags, accept_with, bind, listen, sockopt};
use rustix::process::getuid;

use crate::wake::WaitOutcome;

use super::{
    FdSlot, NativeUnixAddress, NativeUnixSocket, UnixSocketError, deadline_from_ms,
    encode_unix_addr, ensure_positive_buf, socket_unix_stream,
};

const DEFAULT_BACKLOG: i32 = 50;

#[derive(uniffi::Object)]
pub struct NativeUnixServerSocket {
    slot: FdSlot,
    accept_mu: Mutex<()>,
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
        let fd = socket_unix_stream()?;
        if let Some(size) = receive_buffer_size {
            ensure_positive_buf("receive", size)?;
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
        Ok(Arc::new(Self {
            slot: FdSlot::new(fd)?,
            accept_mu: Mutex::new(()),
        }))
    }

    /// Accepts one connection, verifying `SO_PEERCRED.uid == getuid()` when `require_same_uid` is
    /// true. Unblocks immediately with `UnixSocketError::Closed` when `shutdown()` is invoked.
    pub fn accept(
        &self,
        timeout_ms: u32,
        require_same_uid: bool,
        receive_buffer_size: Option<u32>,
    ) -> Result<Arc<NativeUnixSocket>, UnixSocketError> {
        let _guard = lock_unpoison(&self.accept_mu);
        self.slot.with_fd(|fd| {
            self.accept_loop(
                fd,
                deadline_from_ms(timeout_ms),
                require_same_uid,
                receive_buffer_size,
            )
        })
    }

    pub fn set_receive_buffer_size(&self, size: u32) -> Result<(), UnixSocketError> {
        self.slot.set_recv_buf(size)
    }

    pub fn get_receive_buffer_size(&self) -> Result<u32, UnixSocketError> {
        self.slot.recv_buf()
    }

    pub fn set_reuse_address(&self, on: bool) -> Result<(), UnixSocketError> {
        self.slot.set_reuse_addr(on)
    }

    pub fn dup_fd(&self) -> Result<i32, UnixSocketError> {
        self.slot.dup_fd()
    }

    pub fn shutdown(&self) {
        self.slot.close();
    }
}

impl NativeUnixServerSocket {
    fn accept_loop(
        &self,
        fd: BorrowedFd<'_>,
        deadline: Option<Instant>,
        require_same_uid: bool,
        receive_buffer_size: Option<u32>,
    ) -> Result<Arc<NativeUnixSocket>, UnixSocketError> {
        let expected_uid = getuid();
        loop {
            if self.slot.is_closed() {
                return Err(UnixSocketError::Closed);
            }
            match accept_with(fd, SocketFlags::CLOEXEC | SocketFlags::NONBLOCK) {
                Ok(client_fd) => {
                    if self.slot.is_closed() {
                        return Err(UnixSocketError::Closed);
                    }
                    if require_same_uid
                        && !sockopt::socket_peercred(&client_fd)
                            .is_ok_and(|cred| cred.uid == expected_uid)
                    {
                        continue;
                    }
                    if let Some(size) = receive_buffer_size {
                        let _ = sockopt::set_socket_recv_buffer_size(&client_fd, size as usize);
                    }
                    return NativeUnixSocket::from_owned_fd(client_fd);
                }
                Err(Errno::INTR | Errno::CONNABORTED) => {}
                Err(Errno::AGAIN) => {
                    match self
                        .slot
                        .wait(fd, PollFlags::IN, deadline, "poll(accept)")?
                    {
                        WaitOutcome::Woken => return Err(UnixSocketError::Closed),
                        WaitOutcome::TimedOut => {
                            return Err(UnixSocketError::Timeout {
                                detail: "accept timed out".into(),
                            });
                        }
                        WaitOutcome::Ready(revents) if revents.contains(PollFlags::NVAL) => {
                            return Err(UnixSocketError::Closed);
                        }
                        WaitOutcome::Ready(_) => {}
                    }
                }
                Err(err) => {
                    return if self.slot.is_closed() {
                        Err(UnixSocketError::Closed)
                    } else {
                        Err(UnixSocketError::from_errno("accept4", err))
                    };
                }
            }
        }
    }
}
