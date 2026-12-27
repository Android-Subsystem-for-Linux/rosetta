//! Non-blocking full-duplex `AF_UNIX` `SOCK_STREAM` socket backed by `eventfd` wakeup.

use std::io::{IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, IntoRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use asl_foundation::sync::lock_unpoison;
use rustix::event::PollFlags;
use rustix::io::Errno;
use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, Shutdown, bind, connect, recvmsg, sendmsg, shutdown, sockopt,
};

use crate::wake::{WaitOutcome, WakeEvent};

use super::{
    FdSlot, MAX_ANCILLARY_FDS, MAX_PENDING_RECV_FDS, NativePeerCredentials, NativeUnixAddress,
    UnixSocketError, deadline_from_ms, dup_raw_fd_cloexec, encode_unix_addr, ensure_positive_buf,
    ioctl_int_query, socket_unix_stream,
};

#[derive(uniffi::Object)]
pub struct NativeUnixSocket {
    slot: FdSlot,
    read_wake: WakeEvent,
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
        Self::from_owned_fd(socket_unix_stream()?)
    }

    pub fn bind(&self, address: NativeUnixAddress) -> Result<(), UnixSocketError> {
        let addr = encode_unix_addr(&address)?;
        self.slot
            .with_fd(|fd| bind(fd, &addr).map_err(|e| UnixSocketError::from_errno("bind", e)))
    }

    pub fn connect(
        &self,
        address: NativeUnixAddress,
        timeout_ms: u32,
    ) -> Result<(), UnixSocketError> {
        let addr = encode_unix_addr(&address)?;
        let deadline = deadline_from_ms(timeout_ms);
        self.slot
            .with_fd(|fd| self.connect_loop(fd, &addr, deadline))
    }

    /// Reads up to `dst.len()` bytes into a direct `ByteBuffer`. Returns `> 0` bytes read, `0` if
    /// `dst` is empty, or `-1` on EOF / input shutdown.
    pub fn read_into(&self, dst: &mut [u8], timeout_ms: u32) -> Result<i32, UnixSocketError> {
        if dst.is_empty() {
            return Ok(0);
        }
        if self.slot.is_closed() {
            return Err(UnixSocketError::Closed);
        }
        if self.input_shutdown.load(Ordering::Acquire) {
            return Ok(-1);
        }
        let _guard = lock_unpoison(&self.read_mu);
        self.slot
            .with_fd(|fd| self.read_loop(fd, dst, deadline_from_ms(timeout_ms)))
    }

    /// Writes all bytes of `src` from a direct `ByteBuffer`, attaching any staged `SCM_RIGHTS`
    /// FDs to the first write chunk and clearing them once transmitted.
    pub fn write_from(&self, src: &[u8], timeout_ms: u32) -> Result<u32, UnixSocketError> {
        if self.slot.is_closed() {
            return Err(UnixSocketError::Closed);
        }
        if self.output_shutdown.load(Ordering::Acquire) {
            return Err(UnixSocketError::OutputShutdown);
        }
        if src.is_empty() {
            return Ok(0);
        }
        let _guard = lock_unpoison(&self.write_mu);
        self.slot
            .with_fd(|fd| self.write_loop(fd, src, deadline_from_ms(timeout_ms)))
    }

    pub fn available(&self) -> Result<u32, UnixSocketError> {
        if self.input_shutdown.load(Ordering::Acquire) {
            return Ok(0);
        }
        self.slot.with_fd(|fd| {
            rustix::io::ioctl_fionread(fd)
                .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
                .map_err(|e| UnixSocketError::from_errno("ioctl(FIONREAD)", e))
        })
    }

    pub fn pending_output_bytes(&self) -> Result<u32, UnixSocketError> {
        self.slot
            .with_fd(|fd| ioctl_int_query(fd, libc::TIOCOUTQ as libc::c_ulong, "TIOCOUTQ"))
    }

    pub fn shutdown_input(&self) -> Result<(), UnixSocketError> {
        if self.input_shutdown.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        self.slot.with_fd(|fd| {
            shutdown(fd, Shutdown::Read).map_err(|e| UnixSocketError::from_errno("shutdown(RD)", e))
        })?;
        self.read_wake.notify();
        Ok(())
    }

    pub fn shutdown_output(&self) -> Result<(), UnixSocketError> {
        if self.output_shutdown.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        self.slot.with_fd(|fd| {
            shutdown(fd, Shutdown::Write)
                .map_err(|e| UnixSocketError::from_errno("shutdown(WR)", e))
        })
    }

    pub fn set_so_linger(&self, on: bool, seconds: u32) -> Result<(), UnixSocketError> {
        let linger = on.then(|| Duration::from_secs(u64::from(seconds)));
        self.slot.with_fd(|fd| {
            sockopt::set_socket_linger(fd, linger)
                .map_err(|e| UnixSocketError::from_errno("setsockopt(SO_LINGER)", e))
        })
    }

    pub fn get_so_linger(&self) -> Result<i32, UnixSocketError> {
        self.slot.with_fd(|fd| {
            let linger = sockopt::socket_linger(fd)
                .map_err(|e| UnixSocketError::from_errno("getsockopt(SO_LINGER)", e))?;
            Ok(linger.map_or(-1, |d| d.as_secs().min(i32::MAX as u64) as i32))
        })
    }

    pub fn set_receive_buffer_size(&self, size: u32) -> Result<(), UnixSocketError> {
        self.slot.set_recv_buf(size)
    }

    pub fn get_receive_buffer_size(&self) -> Result<u32, UnixSocketError> {
        self.slot.recv_buf()
    }

    pub fn set_send_buffer_size(&self, size: u32) -> Result<(), UnixSocketError> {
        ensure_positive_buf("send", size)?;
        self.slot.with_fd(|fd| {
            sockopt::set_socket_send_buffer_size(fd, size as usize)
                .map_err(|e| UnixSocketError::from_errno("setsockopt(SO_SNDBUF)", e))
        })
    }

    pub fn get_send_buffer_size(&self) -> Result<u32, UnixSocketError> {
        self.slot.with_fd(|fd| {
            let size = sockopt::socket_send_buffer_size(fd)
                .map_err(|e| UnixSocketError::from_errno("getsockopt(SO_SNDBUF)", e))?;
            Ok(size.min(u32::MAX as usize) as u32)
        })
    }

    pub fn set_keep_alive(&self, on: bool) -> Result<(), UnixSocketError> {
        self.slot.with_fd(|fd| {
            sockopt::set_socket_keepalive(fd, on)
                .map_err(|e| UnixSocketError::from_errno("setsockopt(SO_KEEPALIVE)", e))
        })
    }

    pub fn set_reuse_address(&self, on: bool) -> Result<(), UnixSocketError> {
        self.slot.set_reuse_addr(on)
    }

    pub fn peer_credentials(&self) -> Result<NativePeerCredentials, UnixSocketError> {
        self.slot.with_fd(|fd| {
            let cred = sockopt::socket_peercred(fd)
                .map_err(|e| UnixSocketError::from_errno("getsockopt(SO_PEERCRED)", e))?;
            Ok(NativePeerCredentials {
                pid: cred.pid.as_raw_nonzero().get(),
                uid: cred.uid.as_raw(),
                gid: cred.gid.as_raw(),
            })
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
        let owned: Vec<OwnedFd> = raw_fds
            .into_iter()
            .map(dup_raw_fd_cloexec)
            .collect::<Result<_, _>>()?;
        *lock_unpoison(&self.send_fds) = owned;
        Ok(())
    }

    /// Moves out all FDs received via `SCM_RIGHTS` since the previous call.
    pub fn take_received_fds(&self) -> Vec<i32> {
        lock_unpoison(&self.recv_fds)
            .drain(..)
            .map(OwnedFd::into_raw_fd)
            .collect()
    }

    /// Returns a `F_DUPFD_CLOEXEC` duplicate of the underlying socket FD.
    pub fn dup_fd(&self) -> Result<i32, UnixSocketError> {
        self.slot.dup_fd()
    }

    pub fn close_socket(&self) {
        if !self.slot.close() {
            return;
        }
        lock_unpoison(&self.send_fds).clear();
        lock_unpoison(&self.recv_fds).clear();
    }
}

impl NativeUnixSocket {
    pub(crate) fn from_owned_fd(fd: OwnedFd) -> Result<Arc<Self>, UnixSocketError> {
        let read_wake =
            WakeEvent::new().map_err(|e| UnixSocketError::from_errno("eventfd(read)", e))?;
        Ok(Arc::new(Self {
            slot: FdSlot::new(fd)?,
            read_wake,
            input_shutdown: AtomicBool::new(false),
            output_shutdown: AtomicBool::new(false),
            read_mu: Mutex::new(()),
            write_mu: Mutex::new(()),
            send_fds: Mutex::new(Vec::new()),
            recv_fds: Mutex::new(Vec::new()),
        }))
    }

    fn connect_loop(
        &self,
        fd: BorrowedFd<'_>,
        addr: &rustix::net::SocketAddrUnix,
        deadline: Option<Instant>,
    ) -> Result<(), UnixSocketError> {
        loop {
            if self.slot.is_closed() {
                return Err(UnixSocketError::Closed);
            }
            match connect(fd, addr) {
                Ok(()) | Err(Errno::ISCONN) => return Ok(()),
                Err(Errno::INTR) => {}
                Err(Errno::INPROGRESS) => {
                    return match self
                        .slot
                        .wait(fd, PollFlags::OUT, deadline, "poll(connect)")?
                    {
                        WaitOutcome::Woken => Err(UnixSocketError::Closed),
                        WaitOutcome::TimedOut => Err(UnixSocketError::Timeout {
                            detail: "connect timed out".into(),
                        }),
                        WaitOutcome::Ready(_) => match sockopt::socket_error(fd) {
                            Ok(Ok(())) => Ok(()),
                            Ok(Err(err)) => Err(UnixSocketError::from_errno("connect", err)),
                            Err(err) => {
                                Err(UnixSocketError::from_errno("getsockopt(SO_ERROR)", err))
                            }
                        },
                    };
                }
                Err(Errno::AGAIN) => {
                    // On Linux AF_UNIX, non-blocking connect returns EAGAIN when listener backlog
                    // is full; pause briefly (bounded by `deadline`) and retry.
                    let now = Instant::now();
                    if deadline.is_some_and(|limit| now >= limit) {
                        return Err(UnixSocketError::Timeout {
                            detail: "connect timed out".into(),
                        });
                    }
                    let backoff = now + Duration::from_millis(5);
                    let step = Some(deadline.map_or(backoff, |limit| backoff.min(limit)));
                    if let WaitOutcome::Woken =
                        self.slot.wait(fd, PollFlags::OUT, step, "poll(connect)")?
                    {
                        return Err(UnixSocketError::Closed);
                    }
                }
                Err(err) => return Err(UnixSocketError::from_errno("connect", err)),
            }
        }
    }

    fn read_loop(
        &self,
        fd: BorrowedFd<'_>,
        dst: &mut [u8],
        deadline: Option<Instant>,
    ) -> Result<i32, UnixSocketError> {
        let mut cmsg_space =
            [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_ANCILLARY_FDS))];
        loop {
            if self.slot.is_closed() {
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
                    if msg.flags.contains(ReturnFlags::CTRUNC) {
                        return Err(UnixSocketError::Os {
                            errno: Errno::MSGSIZE.raw_os_error(),
                            detail: "recvmsg ancillary data truncated (MSG_CTRUNC)".into(),
                        });
                    }
                    let received: Vec<OwnedFd> = anc
                        .drain()
                        .filter_map(|cmsg| match cmsg {
                            RecvAncillaryMessage::ScmRights(iter) => Some(iter),
                            _ => None,
                        })
                        .flatten()
                        .collect();
                    if !received.is_empty() {
                        let mut pending = lock_unpoison(&self.recv_fds);
                        if pending.len() + received.len() > MAX_PENDING_RECV_FDS {
                            return Err(UnixSocketError::Os {
                                errno: Errno::NOBUFS.raw_os_error(),
                                detail: format!(
                                    "pending recv FDs exceed {MAX_PENDING_RECV_FDS} \
                                     (have {}, got {})",
                                    pending.len(),
                                    received.len()
                                ),
                            });
                        }
                        pending.extend(received);
                    }
                    return Ok(if msg.bytes == 0 { -1 } else { msg.bytes as i32 });
                }
                Err(Errno::INTR) => {}
                Err(Errno::AGAIN) => {
                    match self.slot.wait_read(
                        fd,
                        PollFlags::IN,
                        deadline,
                        &self.read_wake,
                        "poll(read)",
                    )? {
                        WaitOutcome::Woken if self.slot.is_closed() => {
                            return Err(UnixSocketError::Closed);
                        }
                        WaitOutcome::Woken if self.input_shutdown.load(Ordering::Acquire) => {
                            return Ok(-1);
                        }
                        WaitOutcome::TimedOut => {
                            return Err(UnixSocketError::Timeout {
                                detail: "read timed out".into(),
                            });
                        }
                        WaitOutcome::Woken | WaitOutcome::Ready(_) => {}
                    }
                }
                Err(err) => {
                    return if self.slot.is_closed() {
                        Err(UnixSocketError::Closed)
                    } else {
                        Err(UnixSocketError::from_errno("recvmsg", err))
                    };
                }
            }
        }
    }

    fn write_loop(
        &self,
        fd: BorrowedFd<'_>,
        src: &[u8],
        deadline: Option<Instant>,
    ) -> Result<u32, UnixSocketError> {
        let mut staged_fds = std::mem::take(&mut *lock_unpoison(&self.send_fds));
        let mut written = 0usize;
        while written < src.len() {
            if self.slot.is_closed() {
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
                        .slot
                        .wait(fd, PollFlags::OUT, deadline, "poll(write)")?
                    {
                        WaitOutcome::Woken => return Err(UnixSocketError::Closed),
                        WaitOutcome::TimedOut => {
                            if !staged_fds.is_empty() {
                                let mut slot = lock_unpoison(&self.send_fds);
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
                    if self.slot.is_closed() {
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
