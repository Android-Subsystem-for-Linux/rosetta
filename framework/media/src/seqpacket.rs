//! Blocking and timeout-bounded Linux/Android `AF_UNIX` `SOCK_SEQPACKET` helpers with
//! `SCM_RIGHTS` FD passing, `MSG_CMSG_CLOEXEC`, and `MSG_NOSIGNAL`.

use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::path::Path;
use std::time::{Duration, Instant};

use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags,
    SendAncillaryBuffer, SendAncillaryMessage, SendFlags, SocketAddrUnix, SocketFlags, SocketType,
    accept_with, bind, connect, listen, recvmsg, sendmsg, socket_with, socketpair,
};

use crate::sync_fence::poll_fd_deadline;

/// Maximum number of file descriptors transmitted in a single `SCM_RIGHTS` control message.
pub const MAX_SCM_RIGHTS_FDS: usize = 32;

/// Binds and listens on an `AF_UNIX` `SOCK_SEQPACKET` listener socket at `path` (removing any
/// stale socket file first).
pub fn bind_seqpacket_listener(path: &Path) -> io::Result<OwnedFd> {
    let _ = std::fs::remove_file(path);
    let fd = socket_with(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )
    .map_err(io::Error::from)?;

    let addr = SocketAddrUnix::new(path).map_err(io::Error::from)?;
    bind(&fd, &addr).map_err(io::Error::from)?;
    listen(&fd, 16).map_err(io::Error::from)?;
    Ok(fd)
}

/// Accepts one connection from a listener created by [`bind_seqpacket_listener`].
pub fn accept_seqpacket(listener: BorrowedFd<'_>) -> io::Result<OwnedFd> {
    loop {
        match accept_with(listener, SocketFlags::CLOEXEC) {
            Ok(fd) => return Ok(fd),
            Err(rustix::io::Errno::INTR) => {}
            Err(err) => return Err(io::Error::from(err)),
        }
    }
}

/// Connects a client socket to a listener bound by [`bind_seqpacket_listener`].
pub fn connect_seqpacket(path: &Path) -> io::Result<OwnedFd> {
    let fd = socket_with(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )
    .map_err(io::Error::from)?;
    let addr = SocketAddrUnix::new(path).map_err(io::Error::from)?;
    connect(&fd, &addr).map_err(io::Error::from)?;
    Ok(fd)
}

/// Creates a connected `AF_UNIX` `SOCK_SEQPACKET` socket pair with `SOCK_CLOEXEC`.
pub fn create_seqpacket_pair() -> io::Result<(OwnedFd, OwnedFd)> {
    socketpair(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )
    .map_err(io::Error::from)
}

/// Creates a connected `AF_UNIX` `SOCK_STREAM` socket pair with `SOCK_CLOEXEC`, suitable for
/// `AHardwareBuffer_{send,recv}HandleFromUnixSocket`.
pub fn create_stream_pair() -> io::Result<(OwnedFd, OwnedFd)> {
    socketpair(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC,
        None,
    )
    .map_err(io::Error::from)
}

/// Sends one framed message along with optional `SCM_RIGHTS` file descriptors using `MSG_NOSIGNAL`.
pub fn send_seqpacket_with_fds(
    fd: BorrowedFd<'_>,
    payload: &[u8],
    fds: &[BorrowedFd<'_>],
) -> io::Result<usize> {
    if fds.len() > MAX_SCM_RIGHTS_FDS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "SCM_RIGHTS fd count {} exceeds max {MAX_SCM_RIGHTS_FDS}",
                fds.len()
            ),
        ));
    }

    let iov = [IoSlice::new(payload)];
    sendmsg_eintr(fd, &iov, fds)
}

/// Receives one framed message and up to `max_fds` `SCM_RIGHTS` file descriptors with
/// `MSG_CMSG_CLOEXEC`. Returns `Ok((0, Vec::new()))` on clean peer EOF.
pub fn recv_seqpacket_with_fds(
    fd: BorrowedFd<'_>,
    buf: &mut [u8],
    max_fds: usize,
) -> io::Result<(usize, Vec<OwnedFd>)> {
    if max_fds > MAX_SCM_RIGHTS_FDS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("max_fds {max_fds} exceeds {MAX_SCM_RIGHTS_FDS}"),
        ));
    }

    let mut cmsg_space =
        [MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(MAX_SCM_RIGHTS_FDS))];
    loop {
        let mut iov = [IoSliceMut::new(buf)];
        let mut anc = RecvAncillaryBuffer::new(&mut cmsg_space);
        match recvmsg(fd, &mut iov, &mut anc, RecvFlags::CMSG_CLOEXEC) {
            Ok(msg) => {
                let mut fds = Vec::new();
                for cmsg in anc.drain() {
                    if let RecvAncillaryMessage::ScmRights(iter) = cmsg {
                        fds.extend(iter);
                    }
                }
                if msg
                    .flags
                    .intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC)
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "seqpacket payload or SCM_RIGHTS control message truncated",
                    ));
                }
                if fds.len() > max_fds {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "seqpacket received {} fds, exceeding max_fds {max_fds}",
                            fds.len()
                        ),
                    ));
                }
                return Ok((msg.bytes, fds));
            }
            Err(rustix::io::Errno::INTR) => {}
            Err(err) => return Err(io::Error::from(err)),
        }
    }
}

/// Waits up to `timeout` for `fd` to become readable, then receives one framed packet and up to
/// `max_fds` file descriptors. Returns `ErrorKind::TimedOut` if `timeout` elapses before readiness.
pub fn recv_seqpacket_timeout(
    fd: BorrowedFd<'_>,
    buf: &mut [u8],
    max_fds: usize,
    timeout: Duration,
) -> io::Result<(usize, Vec<OwnedFd>)> {
    poll_fd_deadline(
        fd,
        libc::POLLIN,
        Instant::now() + timeout,
        "seqpacket recv timed out",
    )?;
    recv_seqpacket_with_fds(fd, buf, max_fds)
}

/// Waits up to `timeout` for `fd` to become writable, then sends one framed packet with optional
/// file descriptors.
pub fn send_seqpacket_timeout(
    fd: BorrowedFd<'_>,
    payload: &[u8],
    fds: &[BorrowedFd<'_>],
    timeout: Duration,
) -> io::Result<usize> {
    poll_fd_deadline(
        fd,
        libc::POLLOUT,
        Instant::now() + timeout,
        "seqpacket send timed out",
    )?;
    send_seqpacket_with_fds(fd, payload, fds)
}

pub(crate) fn sendmsg_eintr(
    sock: BorrowedFd<'_>,
    iov: &[IoSlice<'_>],
    fds: &[BorrowedFd<'_>],
) -> io::Result<usize> {
    let mut cmsg_buf =
        [MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(MAX_SCM_RIGHTS_FDS))];

    loop {
        let mut anc = SendAncillaryBuffer::new(&mut cmsg_buf);
        if !fds.is_empty() && !anc.push(SendAncillaryMessage::ScmRights(fds)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("SCM_RIGHTS buffer too small for {} fds", fds.len()),
            ));
        }
        match sendmsg(sock, iov, &mut anc, SendFlags::NOSIGNAL) {
            Ok(n) => return Ok(n),
            Err(rustix::io::Errno::INTR) => {}
            Err(err) => return Err(io::Error::from(err)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::os::fd::AsFd;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use rustix::pipe::pipe;

    use super::{
        accept_seqpacket, bind_seqpacket_listener, connect_seqpacket, create_seqpacket_pair,
        recv_seqpacket_timeout, recv_seqpacket_with_fds, send_seqpacket_with_fds,
    };

    #[test]
    fn listener_accept_and_scm_rights_roundtrip() {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("asl-media-seqpkt-{}-{id}.sock", std::process::id()));

        let listener = bind_seqpacket_listener(&path).expect("bind");
        let client = connect_seqpacket(&path).expect("connect");
        let server = accept_seqpacket(listener.as_fd()).expect("accept");

        let (pr, pw) = pipe().expect("pipe");
        rustix::io::write(&pw, b"fd-data").expect("write pipe");
        send_seqpacket_with_fds(client.as_fd(), b"hello-seqpkt", &[pr.as_fd()]).expect("send");

        let mut buf = [0u8; 64];
        let (n, fds) = recv_seqpacket_with_fds(server.as_fd(), &mut buf, 4).expect("recv");
        assert_eq!(&buf[..n], b"hello-seqpkt");
        assert_eq!(fds.len(), 1);
        let flags = rustix::io::fcntl_getfd(&fds[0]).expect("fcntl_getfd");
        assert!(flags.contains(rustix::io::FdFlags::CLOEXEC));

        let mut pipe_out = [0u8; 7];
        let got = rustix::io::read(&fds[0], &mut pipe_out).expect("read transferred fd");
        assert_eq!(&pipe_out[..got], b"fd-data");

        drop(client);
        let (eof_n, eof_fds) =
            recv_seqpacket_with_fds(server.as_fd(), &mut buf, 4).expect("eof recv");
        assert_eq!(eof_n, 0);
        assert!(eof_fds.is_empty());

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn recv_seqpacket_timeout_reports_timed_out() {
        let (a, _b) = create_seqpacket_pair().expect("pair");
        let mut buf = [0u8; 32];
        let err = recv_seqpacket_timeout(a.as_fd(), &mut buf, 2, Duration::from_millis(25))
            .expect_err("expected timeout");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }
}
