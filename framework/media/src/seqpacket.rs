//! Blocking and timeout-bounded `AF_UNIX` message-framed socket helpers (`SOCK_SEQPACKET` on
//! Linux/Android, length-prefixed `SOCK_STREAM` fallback on macOS host tests) with `SCM_RIGHTS`
//! FD passing, `MSG_CMSG_CLOEXEC`, and `MSG_NOSIGNAL`.

use std::ffi::c_int;
use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};
use std::path::Path;
use std::time::{Duration, Instant};

use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, SocketAddrUnix, SocketType, bind, connect, listen, recvmsg,
    sendmsg,
};

/// Maximum number of file descriptors transmitted in a single `SCM_RIGHTS` control message.
pub const MAX_SCM_RIGHTS_FDS: usize = 32;

/// Binds and listens on an `AF_UNIX` `SOCK_SEQPACKET` listener socket at `path` (removing any
/// stale socket file first). Uses `SOCK_STREAM` fallback on macOS for host tests.
pub fn bind_seqpacket_listener(path: &Path) -> io::Result<OwnedFd> {
    let _ = std::fs::remove_file(path);
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let fd = {
        use rustix::net::{SocketFlags, socket_with};
        socket_with(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )
        .map_err(io::Error::from)?
    };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let fd = {
        use rustix::net::socket;
        let sock =
            socket(AddressFamily::UNIX, SocketType::STREAM, None).map_err(io::Error::from)?;
        configure_macos_socket(&sock)?;
        sock
    };

    let addr = SocketAddrUnix::new(path).map_err(io::Error::from)?;
    bind(&fd, &addr).map_err(io::Error::from)?;
    listen(&fd, 16).map_err(io::Error::from)?;
    Ok(fd)
}

/// Accepts one connection from a listener created by [`bind_seqpacket_listener`].
pub fn accept_seqpacket(listener: BorrowedFd<'_>) -> io::Result<OwnedFd> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use rustix::net::{SocketFlags, accept_with};
        loop {
            match accept_with(listener, SocketFlags::CLOEXEC) {
                Ok(fd) => return Ok(fd),
                Err(rustix::io::Errno::INTR) => {}
                Err(err) => return Err(io::Error::from(err)),
            }
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        use rustix::net::accept;
        loop {
            match accept(listener) {
                Ok(fd) => {
                    configure_macos_socket(&fd)?;
                    return Ok(fd);
                }
                Err(rustix::io::Errno::INTR) => {}
                Err(err) => return Err(io::Error::from(err)),
            }
        }
    }
}

/// Connects a client socket to a listener bound by [`bind_seqpacket_listener`].
pub fn connect_seqpacket(path: &Path) -> io::Result<OwnedFd> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let fd = {
        use rustix::net::{SocketFlags, socket_with};
        socket_with(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )
        .map_err(io::Error::from)?
    };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let fd = {
        use rustix::net::socket;
        let sock =
            socket(AddressFamily::UNIX, SocketType::STREAM, None).map_err(io::Error::from)?;
        configure_macos_socket(&sock)?;
        sock
    };
    let addr = SocketAddrUnix::new(path).map_err(io::Error::from)?;
    connect(&fd, &addr).map_err(io::Error::from)?;
    Ok(fd)
}

/// Creates a connected `AF_UNIX` `SOCK_SEQPACKET` socket pair (`SOCK_STREAM` fallback on macOS).
pub fn create_seqpacket_pair() -> io::Result<(OwnedFd, OwnedFd)> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use rustix::net::{SocketFlags, socketpair};
        socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )
        .map_err(io::Error::from)
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        create_stream_pair()
    }
}

/// Creates a connected `AF_UNIX` `SOCK_STREAM` socket pair with `FD_CLOEXEC` (and `SO_NOSIGPIPE`
/// on macOS), suitable for `AHardwareBuffer_{send,recv}HandleFromUnixSocket`.
pub fn create_stream_pair() -> io::Result<(OwnedFd, OwnedFd)> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use rustix::net::{SocketFlags, socketpair};
        socketpair(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::CLOEXEC,
            None,
        )
        .map_err(io::Error::from)
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        use rustix::net::{SocketFlags, socketpair};
        let (a, b) = socketpair(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::empty(),
            None,
        )
        .map_err(io::Error::from)?;
        configure_macos_socket(&a)?;
        configure_macos_socket(&b)?;
        Ok((a, b))
    }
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

    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let iov = [IoSlice::new(payload)];
        sendmsg_eintr(fd, &iov, fds)
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let len_u32 = u32::try_from(payload.len()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "seqpacket payload exceeds u32")
        })?;
        let mut framed = Vec::with_capacity(4 + payload.len());
        framed.extend_from_slice(&len_u32.to_le_bytes());
        framed.extend_from_slice(payload);
        let mut sent = 0usize;
        while sent < framed.len() {
            let chunk_fds = if sent == 0 { fds } else { &[] };
            let iov = [IoSlice::new(&framed[sent..])];
            let n = sendmsg_eintr(fd, &iov, chunk_fds)?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "short sendmsg on unix stream fallback",
                ));
            }
            sent += n;
        }
        Ok(payload.len())
    }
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

    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        recv_seqpacket_native(fd, buf, max_fds)
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        recv_seqpacket_stream_fallback(fd, buf, max_fds)
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn recv_seqpacket_native(
    fd: BorrowedFd<'_>,
    buf: &mut [u8],
    max_fds: usize,
) -> io::Result<(usize, Vec<OwnedFd>)> {
    use rustix::net::ReturnFlags;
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

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn recv_seqpacket_stream_fallback(
    fd: BorrowedFd<'_>,
    buf: &mut [u8],
    max_fds: usize,
) -> io::Result<(usize, Vec<OwnedFd>)> {
    let mut len_buf = [0u8; 4];
    let mut fds = Vec::new();
    let got_hdr = read_stream_exact_with_fds(fd, &mut len_buf, &mut fds, true)?;
    if !got_hdr {
        return Ok((0, Vec::new()));
    }
    let pkt_len = u32::from_le_bytes(len_buf) as usize;
    if pkt_len > buf.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("seqpacket length {pkt_len} exceeds buffer {}", buf.len()),
        ));
    }
    if pkt_len > 0 && !read_stream_exact_with_fds(fd, &mut buf[..pkt_len], &mut fds, false)? {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "truncated unix stream packet",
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
    Ok((pkt_len, fds))
}

/// Waits up to `timeout` for `fd` to become readable, then receives one framed packet and up to
/// `max_fds` file descriptors. Returns `ErrorKind::TimedOut` if `timeout` elapses before readiness.
pub fn recv_seqpacket_timeout(
    fd: BorrowedFd<'_>,
    buf: &mut [u8],
    max_fds: usize,
    timeout: Duration,
) -> io::Result<(usize, Vec<OwnedFd>)> {
    wait_poll_ready(fd, libc::POLLIN, timeout, "seqpacket recv timed out")?;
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
    wait_poll_ready(fd, libc::POLLOUT, timeout, "seqpacket send timed out")?;
    send_seqpacket_with_fds(fd, payload, fds)
}

fn wait_poll_ready(
    fd: BorrowedFd<'_>,
    events: libc::c_short,
    timeout: Duration,
    timeout_msg: &str,
) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    let raw = fd.as_raw_fd();
    loop {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err(io::Error::new(io::ErrorKind::TimedOut, timeout_msg));
        };
        let wait_ms = remaining.as_millis().clamp(1, i32::MAX as u128) as c_int;
        let mut pfd = libc::pollfd {
            fd: raw,
            events,
            revents: 0,
        };
        // SAFETY: `pfd` is a valid stack `pollfd` with count 1.
        let rc = unsafe { libc::poll(&mut pfd, 1, wait_ms) };
        if rc > 0 {
            if (pfd.revents & libc::POLLNVAL) != 0 {
                return Err(io::Error::from_raw_os_error(libc::EBADF));
            }
            return Ok(());
        }
        if rc == 0 {
            continue;
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(err);
    }
}

pub(crate) fn sendmsg_eintr(
    sock: BorrowedFd<'_>,
    iov: &[IoSlice<'_>],
    fds: &[BorrowedFd<'_>],
) -> io::Result<usize> {
    let mut cmsg_buf =
        [MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(MAX_SCM_RIGHTS_FDS))];
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let flags = SendFlags::NOSIGNAL;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let flags = SendFlags::empty();

    loop {
        let mut anc = SendAncillaryBuffer::new(&mut cmsg_buf);
        if !fds.is_empty() && !anc.push(SendAncillaryMessage::ScmRights(fds)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("SCM_RIGHTS buffer too small for {} fds", fds.len()),
            ));
        }
        match sendmsg(sock, iov, &mut anc, flags) {
            Ok(n) => return Ok(n),
            Err(rustix::io::Errno::INTR) => {}
            Err(err) => return Err(io::Error::from(err)),
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn configure_macos_socket(fd: &OwnedFd) -> io::Result<()> {
    rustix::io::ioctl_fioclex(fd).map_err(io::Error::from)?;
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "netbsd"
    ))]
    let _ = rustix::net::sockopt::set_socket_nosigpipe(fd, true);
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn read_stream_exact_with_fds(
    fd: BorrowedFd<'_>,
    dst: &mut [u8],
    fds_out: &mut Vec<OwnedFd>,
    allow_clean_eof: bool,
) -> io::Result<bool> {
    let mut cmsg_space =
        [MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(MAX_SCM_RIGHTS_FDS))];
    let mut off = 0usize;
    while off < dst.len() {
        let mut iov = [IoSliceMut::new(&mut dst[off..])];
        let mut anc = RecvAncillaryBuffer::new(&mut cmsg_space);
        let msg = match recvmsg(fd, &mut iov, &mut anc, RecvFlags::empty()) {
            Ok(m) => m,
            Err(rustix::io::Errno::INTR) => continue,
            Err(err) => return Err(io::Error::from(err)),
        };
        for cmsg in anc.drain() {
            if let RecvAncillaryMessage::ScmRights(iter) = cmsg {
                for recv_fd in iter {
                    let _ = rustix::io::ioctl_fioclex(&recv_fd);
                    fds_out.push(recv_fd);
                }
            }
        }
        if msg.bytes == 0 {
            if allow_clean_eof && off == 0 {
                return Ok(false);
            }
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unexpected EOF on unix stream",
            ));
        }
        off += msg.bytes;
    }
    Ok(true)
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
