//! Non-blocking full-duplex `AF_UNIX` `SOCK_STREAM` socket backed by `eventfd` wakeup.

use std::io::{IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, IntoRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use rustix::event::PollFlags;
use rustix::io::Errno;
use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, Shutdown, SocketFlags, SocketType, bind, connect, recvmsg,
    sendmsg, shutdown, socket_with, sockopt,
};

use crate::wake::{WaitOutcome, WakeEvent};

use super::{
    MAX_ANCILLARY_FDS, NativePeerCredentials, NativeUnixAddress, UnixSocketError, deadline_from_ms,
    dup_raw_fd_cloexec, encode_unix_addr, ioctl_int_query,
};

#[derive(uniffi::Object)]
pub struct NativeUnixSocket {
    fd: RwLock<Option<OwnedFd>>,
    wake: WakeEvent,
    closed: AtomicBool,
    input_shutdown: AtomicBool,
    output_shutdown: AtomicBool,
    read_mu: Mutex<()>,
    write_mu: Mutex<()>,
    send_fds: Mutex<Vec<OwnedFd>>,
    recv_fds: Mutex<Vec<OwnedFd>>,
}

#[uniffi::export]
impl NativeUnixSocket {
    #[uniffi::constructor]
    pub fn new() -> Result<Arc<Self>, UnixSocketError> {
        let fd = socket_with(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
            None,
        )
        .map_err(|e| UnixSocketError::from_errno("socket(AF_UNIX)", e))?;
        Self::from_owned_fd(fd)
    }

    #[expect(
        clippy::needless_pass_by_value,
        reason = "UniFFI record parameters cross FFI by value"
    )]
    pub fn bind(&self, address: NativeUnixAddress) -> Result<(), UnixSocketError> {
        let addr = encode_unix_addr(&address)?;
        let guard = self.borrow_fd()?;
        let fd = guard.as_ref().ok_or(UnixSocketError::Closed)?;
        bind(fd, &addr).map_err(|e| UnixSocketError::from_errno("bind", e))
    }

    #[expect(
        clippy::needless_pass_by_value,
        reason = "UniFFI record parameters cross FFI by value"
    )]
    pub fn connect(
        &self,
        address: NativeUnixAddress,
        timeout_ms: u32,
    ) -> Result<(), UnixSocketError> {
        let addr = encode_unix_addr(&address)?;
        let deadline = deadline_from_ms(timeout_ms);
        let guard = self.borrow_fd()?;
        let result = self.connect_with_guard(&guard, &addr, deadline);
        drop(guard);
        self.reap_if_closed();
        result
    }

    /// Reads up to `dst.len()` bytes into a direct `ByteBuffer`. Returns `> 0` bytes read, `0` if
    /// `dst` is empty, or `-1` on EOF / input shutdown.
    pub fn read_into(&self, dst: &mut [u8], timeout_ms: u32) -> Result<i32, UnixSocketError> {
        if dst.is_empty() {
            return Ok(0);
        }
        if self.closed.load(Ordering::Acquire) {
            return Err(UnixSocketError::Closed);
        }
        if self.input_shutdown.load(Ordering::Acquire) {
            return Ok(-1);
        }
        let _read_guard = self
            .read_mu
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fd_guard = self.borrow_fd()?;
        let result = self.read_with_guard(&fd_guard, dst, deadline_from_ms(timeout_ms));
        drop(fd_guard);
        self.reap_if_closed();
        result
    }

    /// Writes all bytes of `src` from a direct `ByteBuffer`, attaching any staged `SCM_RIGHTS`
    /// FDs to the first write chunk and clearing them once transmitted.
    pub fn write_from(&self, src: &[u8], timeout_ms: u32) -> Result<u32, UnixSocketError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(UnixSocketError::Closed);
        }
        if self.output_shutdown.load(Ordering::Acquire) {
            return Err(UnixSocketError::OutputShutdown);
        }
        if src.is_empty() {
            return Ok(0);
        }
        let _write_guard = self
            .write_mu
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fd_guard = self.borrow_fd()?;
        let result = self.write_with_guard(&fd_guard, src, deadline_from_ms(timeout_ms));
        drop(fd_guard);
        self.reap_if_closed();
        result
    }

    pub fn available(&self) -> Result<u32, UnixSocketError> {
        if self.input_shutdown.load(Ordering::Acquire) {
            return Ok(0);
        }
        let guard = self.borrow_fd()?;
        let fd = guard.as_ref().ok_or(UnixSocketError::Closed)?;
        ioctl_int_query(fd.as_fd(), libc::FIONREAD as libc::c_ulong, "FIONREAD")
    }

    pub fn pending_output_bytes(&self) -> Result<u32, UnixSocketError> {
        let guard = self.borrow_fd()?;
        let fd = guard.as_ref().ok_or(UnixSocketError::Closed)?;
        ioctl_int_query(fd.as_fd(), libc::TIOCOUTQ as libc::c_ulong, "TIOCOUTQ")
    }

    pub fn shutdown_input(&self) -> Result<(), UnixSocketError> {
        if self.input_shutdown.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let guard = self.borrow_fd()?;
        let fd = guard.as_ref().ok_or(UnixSocketError::Closed)?;
        shutdown(fd, Shutdown::Read).map_err(|e| UnixSocketError::from_errno("shutdown(RD)", e))?;
        self.wake.notify();
        Ok(())
    }

    pub fn shutdown_output(&self) -> Result<(), UnixSocketError> {
        if self.output_shutdown.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let guard = self.borrow_fd()?;
        let fd = guard.as_ref().ok_or(UnixSocketError::Closed)?;
        shutdown(fd, Shutdown::Write).map_err(|e| UnixSocketError::from_errno("shutdown(WR)", e))
    }

    pub fn set_so_linger(&self, on: bool, seconds: u32) -> Result<(), UnixSocketError> {
        let guard = self.borrow_fd()?;
        let fd = guard.as_ref().ok_or(UnixSocketError::Closed)?;
        let linger = on.then(|| Duration::from_secs(u64::from(seconds)));
        sockopt::set_socket_linger(fd, linger)
            .map_err(|e| UnixSocketError::from_errno("setsockopt(SO_LINGER)", e))
    }

    pub fn get_so_linger(&self) -> Result<i32, UnixSocketError> {
        let guard = self.borrow_fd()?;
        let fd = guard.as_ref().ok_or(UnixSocketError::Closed)?;
        let linger = sockopt::socket_linger(fd)
            .map_err(|e| UnixSocketError::from_errno("getsockopt(SO_LINGER)", e))?;
        Ok(linger.map_or(-1, |d| d.as_secs().min(i32::MAX as u64) as i32))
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

    pub fn set_send_buffer_size(&self, size: u32) -> Result<(), UnixSocketError> {
        if size == 0 {
            return Err(UnixSocketError::InvalidArgument {
                detail: "send buffer size must be positive".into(),
            });
        }
        let guard = self.borrow_fd()?;
        let fd = guard.as_ref().ok_or(UnixSocketError::Closed)?;
        sockopt::set_socket_send_buffer_size(fd, size as usize)
            .map_err(|e| UnixSocketError::from_errno("setsockopt(SO_SNDBUF)", e))
    }

    pub fn get_send_buffer_size(&self) -> Result<u32, UnixSocketError> {
        let guard = self.borrow_fd()?;
        let fd = guard.as_ref().ok_or(UnixSocketError::Closed)?;
        let size = sockopt::socket_send_buffer_size(fd)
            .map_err(|e| UnixSocketError::from_errno("getsockopt(SO_SNDBUF)", e))?;
        Ok(size.min(u32::MAX as usize) as u32)
    }

    pub fn set_keep_alive(&self, on: bool) -> Result<(), UnixSocketError> {
        let guard = self.borrow_fd()?;
        let fd = guard.as_ref().ok_or(UnixSocketError::Closed)?;
        sockopt::set_socket_keepalive(fd, on)
            .map_err(|e| UnixSocketError::from_errno("setsockopt(SO_KEEPALIVE)", e))
    }

    pub fn set_reuse_address(&self, on: bool) -> Result<(), UnixSocketError> {
        let guard = self.borrow_fd()?;
        let fd = guard.as_ref().ok_or(UnixSocketError::Closed)?;
        sockopt::set_socket_reuseaddr(fd, on)
            .map_err(|e| UnixSocketError::from_errno("setsockopt(SO_REUSEADDR)", e))
    }

    pub fn peer_credentials(&self) -> Result<NativePeerCredentials, UnixSocketError> {
        let guard = self.borrow_fd()?;
        let fd = guard.as_ref().ok_or(UnixSocketError::Closed)?;
        let cred = sockopt::socket_peercred(fd)
            .map_err(|e| UnixSocketError::from_errno("getsockopt(SO_PEERCRED)", e))?;
        Ok(NativePeerCredentials {
            pid: cred.pid.as_raw_nonzero().get(),
            uid: cred.uid.as_raw(),
            gid: cred.gid.as_raw(),
        })
    }

    /// Stages duplicated copies of `raw_fds` to be sent via `SCM_RIGHTS` on the next write.
    /// Passing an empty list clears staged FDs.
    pub fn set_send_fds(&self, raw_fds: Vec<i32>) -> Result<(), UnixSocketError> {
        if raw_fds.len() > MAX_ANCILLARY_FDS {
            return Err(UnixSocketError::InvalidArgument {
                detail: format!(
                    "SCM_RIGHTS count {} exceeds max {MAX_ANCILLARY_FDS}",
                    raw_fds.len()
                ),
            });
        }
        let mut owned = Vec::with_capacity(raw_fds.len());
        for raw in raw_fds {
            owned.push(dup_raw_fd_cloexec(raw)?);
        }
        let mut slot = self
            .send_fds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = owned;
        Ok(())
    }

    /// Moves out all FDs received via `SCM_RIGHTS` since the previous call.
    pub fn take_received_fds(&self) -> Vec<i32> {
        let mut slot = self
            .recv_fds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        slot.drain(..).map(OwnedFd::into_raw_fd).collect()
    }

    /// Returns a `F_DUPFD_CLOEXEC` duplicate of the underlying socket FD.
    pub fn dup_fd(&self) -> Result<i32, UnixSocketError> {
        let guard = self.borrow_fd()?;
        let fd = guard.as_ref().ok_or(UnixSocketError::Closed)?;
        let dup = rustix::io::fcntl_dupfd_cloexec(fd, 0)
            .map_err(|e| UnixSocketError::from_errno("fcntl(F_DUPFD_CLOEXEC)", e))?;
        Ok(dup.into_raw_fd())
    }

    pub fn close_socket(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.wake.notify();
        self.reap_if_closed();
        self.send_fds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.recv_fds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
}

impl NativeUnixSocket {
    pub(crate) fn from_owned_fd(fd: OwnedFd) -> Result<Arc<Self>, UnixSocketError> {
        let wake = WakeEvent::new().map_err(|e| UnixSocketError::from_errno("eventfd", e))?;
        Ok(Arc::new(Self {
            fd: RwLock::new(Some(fd)),
            wake,
            closed: AtomicBool::new(false),
            input_shutdown: AtomicBool::new(false),
            output_shutdown: AtomicBool::new(false),
            read_mu: Mutex::new(()),
            write_mu: Mutex::new(()),
            send_fds: Mutex::new(Vec::new()),
            recv_fds: Mutex::new(Vec::new()),
        }))
    }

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

    fn connect_with_guard(
        &self,
        guard: &Option<OwnedFd>,
        addr: &rustix::net::SocketAddrUnix,
        deadline: Option<Instant>,
    ) -> Result<(), UnixSocketError> {
        let fd = guard.as_ref().ok_or(UnixSocketError::Closed)?;
        loop {
            if self.closed.load(Ordering::Acquire) {
                return Err(UnixSocketError::Closed);
            }
            match connect(fd, addr) {
                Ok(()) | Err(Errno::ISCONN) => return Ok(()),
                Err(Errno::INTR) => {}
                Err(Errno::INPROGRESS) => {
                    return self.await_connect_complete(fd.as_fd(), deadline);
                }
                Err(Errno::AGAIN) => {
                    // On Linux AF_UNIX, a non-blocking connect returns EAGAIN when the listener's
                    // backlog is full; wait briefly or until closed/timed out, then retry.
                    let step = match deadline {
                        Some(limit) => {
                            let now = Instant::now();
                            if now >= limit {
                                return Err(UnixSocketError::Timeout {
                                    detail: "connect timed out".into(),
                                });
                            }
                            Some((now + Duration::from_millis(5)).min(limit))
                        }
                        None => Some(Instant::now() + Duration::from_millis(5)),
                    };
                    if let WaitOutcome::Woken = self
                        .wake
                        .wait_fd(fd.as_fd(), PollFlags::OUT, step, &self.closed)
                        .map_err(|e| UnixSocketError::from_errno("poll(connect)", e))?
                    {
                        return Err(UnixSocketError::Closed);
                    }
                }
                Err(err) => return Err(UnixSocketError::from_errno("connect", err)),
            }
        }
    }

    fn await_connect_complete(
        &self,
        fd: BorrowedFd<'_>,
        deadline: Option<Instant>,
    ) -> Result<(), UnixSocketError> {
        match self
            .wake
            .wait_fd(fd, PollFlags::OUT, deadline, &self.closed)
            .map_err(|e| UnixSocketError::from_errno("poll(connect)", e))?
        {
            WaitOutcome::Woken => Err(UnixSocketError::Closed),
            WaitOutcome::TimedOut => Err(UnixSocketError::Timeout {
                detail: "connect timed out".into(),
            }),
            WaitOutcome::Ready(_) => match sockopt::socket_error(fd) {
                Ok(Ok(())) => Ok(()),
                Ok(Err(err)) => Err(UnixSocketError::from_errno("connect", err)),
                Err(err) => Err(UnixSocketError::from_errno("getsockopt(SO_ERROR)", err)),
            },
        }
    }

    fn read_with_guard(
        &self,
        guard: &Option<OwnedFd>,
        dst: &mut [u8],
        deadline: Option<Instant>,
    ) -> Result<i32, UnixSocketError> {
        let fd = guard.as_ref().ok_or(UnixSocketError::Closed)?;
        let mut cmsg_space =
            [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_ANCILLARY_FDS))];
        loop {
            if self.closed.load(Ordering::Acquire) {
                return Err(UnixSocketError::Closed);
            }
            if self.input_shutdown.load(Ordering::Acquire) {
                return Ok(-1);
            }
            let mut iov = [IoSliceMut::new(dst)];
            let mut anc = RecvAncillaryBuffer::new(&mut cmsg_space);
            match recvmsg(
                fd,
                &mut iov,
                &mut anc,
                RecvFlags::DONTWAIT | RecvFlags::CMSG_CLOEXEC,
            ) {
                Ok(msg) => {
                    let mut received = Vec::new();
                    for cmsg in anc.drain() {
                        if let RecvAncillaryMessage::ScmRights(iter) = cmsg {
                            received.extend(iter);
                        }
                    }
                    if !received.is_empty() {
                        self.recv_fds
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .extend(received);
                    }
                    if msg.bytes == 0 {
                        return Ok(-1);
                    }
                    return Ok(msg.bytes as i32);
                }
                Err(Errno::INTR) => {}
                Err(Errno::AGAIN) => {
                    match self
                        .wake
                        .wait_fd(fd.as_fd(), PollFlags::IN, deadline, &self.closed)
                        .map_err(|e| UnixSocketError::from_errno("poll(read)", e))?
                    {
                        WaitOutcome::Woken => {
                            if self.closed.load(Ordering::Acquire) {
                                return Err(UnixSocketError::Closed);
                            }
                            if self.input_shutdown.load(Ordering::Acquire) {
                                return Ok(-1);
                            }
                        }
                        WaitOutcome::TimedOut => {
                            return Err(UnixSocketError::Timeout {
                                detail: "read timed out".into(),
                            });
                        }
                        WaitOutcome::Ready(_) => {}
                    }
                }
                Err(err) => {
                    if self.closed.load(Ordering::Acquire) {
                        return Err(UnixSocketError::Closed);
                    }
                    return Err(UnixSocketError::from_errno("recvmsg", err));
                }
            }
        }
    }

    fn write_with_guard(
        &self,
        guard: &Option<OwnedFd>,
        src: &[u8],
        deadline: Option<Instant>,
    ) -> Result<u32, UnixSocketError> {
        let fd = guard.as_ref().ok_or(UnixSocketError::Closed)?;
        let mut staged_fds = {
            let mut slot = self
                .send_fds
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *slot)
        };
        let mut written = 0usize;
        while written < src.len() {
            if self.closed.load(Ordering::Acquire) {
                return Err(UnixSocketError::Closed);
            }
            if self.output_shutdown.load(Ordering::Acquire) {
                return Err(UnixSocketError::OutputShutdown);
            }
            let iov = [IoSlice::new(&src[written..])];
            let borrowed_fds: Vec<BorrowedFd<'_>> = staged_fds.iter().map(AsFd::as_fd).collect();
            let mut cmsg_space =
                [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_ANCILLARY_FDS))];
            let mut anc = SendAncillaryBuffer::new(&mut cmsg_space);
            if !borrowed_fds.is_empty() && !anc.push(SendAncillaryMessage::ScmRights(&borrowed_fds))
            {
                return Err(UnixSocketError::InvalidArgument {
                    detail: format!("SCM_RIGHTS buffer overflow for {} fds", borrowed_fds.len()),
                });
            }
            match sendmsg(
                fd,
                &iov,
                &mut anc,
                SendFlags::DONTWAIT | SendFlags::NOSIGNAL,
            ) {
                Ok(0) => {
                    return Err(UnixSocketError::Os {
                        errno: libc::EPIPE,
                        detail: "sendmsg returned 0 bytes".into(),
                    });
                }
                Ok(n) => {
                    staged_fds.clear();
                    written += n;
                }
                Err(Errno::INTR) => {}
                Err(Errno::AGAIN) => {
                    match self
                        .wake
                        .wait_fd(fd.as_fd(), PollFlags::OUT, deadline, &self.closed)
                        .map_err(|e| UnixSocketError::from_errno("poll(write)", e))?
                    {
                        WaitOutcome::Woken => return Err(UnixSocketError::Closed),
                        WaitOutcome::TimedOut => {
                            if !staged_fds.is_empty() {
                                let mut slot = self
                                    .send_fds
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                if slot.is_empty() {
                                    *slot = staged_fds;
                                }
                            }
                            return Err(UnixSocketError::Timeout {
                                detail: "write timed out".into(),
                            });
                        }
                        WaitOutcome::Ready(_) => {}
                    }
                }
                Err(err) => {
                    if self.closed.load(Ordering::Acquire) {
                        return Err(UnixSocketError::Closed);
                    }
                    if self.output_shutdown.load(Ordering::Acquire) {
                        return Err(UnixSocketError::OutputShutdown);
                    }
                    return Err(UnixSocketError::from_errno("sendmsg", err));
                }
            }
        }
        Ok(written as u32)
    }
}
