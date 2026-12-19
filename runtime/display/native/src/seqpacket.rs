//! Shared async `AF_UNIX` message-framed socket helpers (`SOCK_SEQPACKET` on Linux/Android,
//! length-prefixed `SOCK_STREAM` fallback on macOS host unit tests) with `SCM_RIGHTS` support.

use std::future::Future;
use std::io::{self, IoSlice, IoSliceMut};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use log::warn;
use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, SocketAddrUnix, SocketType, bind, listen, recvmsg, sendmsg,
};
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::util::MutexUnpoisonExt;

const SEND_TIMEOUT: Duration = Duration::from_secs(1);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

/// Managed background Tokio socket server task with cooperative stop signal, bounded graceful
/// shutdown, fallback abort when dropped inside a runtime, and socket-file cleanup.
pub(crate) struct SocketTask {
    label: &'static str,
    socket_path: PathBuf,
    stop_tx: watch::Sender<bool>,
    rt_handle: tokio::runtime::Handle,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl SocketTask {
    pub(crate) fn spawn<F>(
        label: &'static str,
        socket_path: PathBuf,
        handle: &tokio::runtime::Handle,
        make_fut: impl FnOnce(watch::Receiver<bool>) -> F,
    ) -> Self
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let (stop_tx, stop_rx) = watch::channel(false);
        let task = handle.spawn(make_fut(stop_rx));
        Self {
            label,
            socket_path,
            stop_tx,
            rt_handle: handle.clone(),
            task: Mutex::new(Some(task)),
        }
    }

    pub(crate) async fn shutdown(&self) {
        let _ = self.stop_tx.send(true);
        let handle = self.task.lock_unpoison().take();
        if let Some(mut handle) = handle
            && tokio::time::timeout(SHUTDOWN_TIMEOUT, &mut handle)
                .await
                .is_err()
        {
            warn!("{} shutdown timed out; aborting task", self.label);
            handle.abort();
            let _ = handle.await;
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }

    pub(crate) fn stop(&self) {
        if tokio::runtime::Handle::try_current().is_err() {
            self.rt_handle.block_on(self.shutdown());
            return;
        }
        let _ = self.stop_tx.send(true);
        if let Some(handle) = self.task.lock_unpoison().take() {
            handle.abort();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

impl Drop for SocketTask {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Registers an exclusively owned non-blocking socket/pipe `OwnedFd` with Tokio's reactor.
pub(crate) fn register_fd(fd: OwnedFd, interest: Interest) -> io::Result<AsyncFd<OwnedFd>> {
    // SAFETY: Caller transfers exclusive ownership of a valid non-blocking `OwnedFd` to `AsyncFd`,
    // which deregisters it before closing the descriptor on drop.
    Ok(unsafe { AsyncFd::register_with_interest(fd, interest) }?)
}

/// Non-blocking `AF_UNIX` listener wrapper that handles spurious `WouldBlock` wakeups cleanly.
pub(crate) struct AsyncSeqpacketListener(AsyncFd<OwnedFd>);

impl AsyncSeqpacketListener {
    pub(crate) fn new(listener: OwnedFd) -> io::Result<Self> {
        register_fd(listener, Interest::READABLE).map(Self)
    }

    pub(crate) async fn accept_next(&self) -> io::Result<OwnedFd> {
        loop {
            let mut guard = self.0.readable().await?;
            match guard.try_io(|inner| accept_nonblocking(inner.get_ref())) {
                Ok(result) => return result,
                Err(_would_block) => {}
            }
        }
    }
}

pub fn bind_listener(path: &Path) -> Result<OwnedFd, String> {
    let _ = std::fs::remove_file(path);
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let fd = {
        use rustix::net::{SocketFlags, socket_with};
        socket_with(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
            None,
        )
        .map_err(|e| format!("socket(SEQPACKET): {e}"))?
    };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let fd = {
        use rustix::net::socket;
        let sock = socket(AddressFamily::UNIX, SocketType::STREAM, None)
            .map_err(|e| format!("socket(STREAM): {e}"))?;
        configure_nonblock_cloexec(&sock)?;
        sock
    };

    let addr =
        SocketAddrUnix::new(path).map_err(|e| format!("unix addr {}: {e}", path.display()))?;
    bind(&fd, &addr).map_err(|e| format!("bind({}): {e}", path.display()))?;
    listen(&fd, 16).map_err(|e| format!("listen({}): {e}", path.display()))?;
    Ok(fd)
}

pub fn create_socketpair() -> Result<(OwnedFd, OwnedFd), String> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use rustix::net::{SocketFlags, socketpair};
        socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
            None,
        )
        .map_err(|e| format!("socketpair(SEQPACKET): {e}"))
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
        .map_err(|e| format!("socketpair(STREAM): {e}"))?;
        configure_nonblock_cloexec(&a)?;
        configure_nonblock_cloexec(&b)?;
        Ok((a, b))
    }
}

pub fn accept_nonblocking(listener: &OwnedFd) -> io::Result<OwnedFd> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use rustix::net::{SocketFlags, accept_with};
        accept_with(listener, SocketFlags::CLOEXEC | SocketFlags::NONBLOCK).map_err(io::Error::from)
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        use rustix::net::accept;
        let conn = accept(listener).map_err(io::Error::from)?;
        configure_nonblock_cloexec(&conn).map_err(io::Error::other)?;
        Ok(conn)
    }
}

pub async fn recv_packet_async(
    async_conn: &AsyncFd<OwnedFd>,
    stop_rx: &mut watch::Receiver<bool>,
    buf: &mut [u8],
) -> Option<(usize, Vec<OwnedFd>)> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        loop {
            if *stop_rx.borrow() {
                return None;
            }
            let mut guard = tokio::select! {
                biased;
                _ = stop_rx.changed() => return None,
                ready = async_conn.readable() => ready.ok()?,
            };
            match guard.try_io(|inner| recv_seqpacket_nonblocking(inner.get_ref(), buf)) {
                Ok(Ok((0, _)) | Err(_)) => return None,
                Ok(Ok(pkt)) => return Some(pkt),
                Err(_would_block) => {}
            }
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let mut len_buf = [0u8; 4];
        let mut fds = Vec::new();
        read_stream_exact(async_conn, stop_rx, &mut len_buf, &mut fds).await?;
        let pkt_len = u32::from_le_bytes(len_buf) as usize;
        if pkt_len == 0 || pkt_len > buf.len() {
            return None;
        }
        read_stream_exact(async_conn, stop_rx, &mut buf[..pkt_len], &mut fds).await?;
        Some((pkt_len, fds))
    }
}

/// Asynchronously sends one framed packet (plus optional `SCM_RIGHTS` FDs) over `async_conn`
/// (which must be registered with `Interest::WRITABLE`) without blocking a Tokio worker thread.
pub async fn send_packet_async(
    async_conn: &AsyncFd<OwnedFd>,
    payload: &[u8],
    fds: &[BorrowedFd<'_>],
) -> Result<(), String> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let send_fut = async {
        let iov = [IoSlice::new(payload)];
        loop {
            let mut guard = async_conn
                .writable()
                .await
                .map_err(|e| format!("seqpacket writable: {e}"))?;
            match guard.try_io(|inner| sendmsg_once(inner.get_ref().as_fd(), &iov, fds)) {
                Ok(Ok(_)) => return Ok(()),
                Ok(Err(err)) => return Err(format!("seqpacket sendmsg: {err}")),
                Err(_would_block) => {}
            }
        }
    };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let send_fut = async {
        let len_hdr = (payload.len() as u32).to_le_bytes();
        let mut framed = Vec::with_capacity(4 + payload.len());
        framed.extend_from_slice(&len_hdr);
        framed.extend_from_slice(payload);
        let mut sent = 0usize;
        while sent < framed.len() {
            let mut guard = async_conn
                .writable()
                .await
                .map_err(|e| format!("seqpacket writable: {e}"))?;
            let chunk_fds = if sent == 0 { fds } else { &[] };
            let iov = [IoSlice::new(&framed[sent..])];
            match guard.try_io(|inner| sendmsg_once(inner.get_ref().as_fd(), &iov, chunk_fds)) {
                Ok(Ok(0)) => return Err("short unix sendmsg".into()),
                Ok(Ok(n)) => sent += n,
                Ok(Err(err)) => return Err(format!("seqpacket sendmsg: {err}")),
                Err(_would_block) => {}
            }
        }
        Ok(())
    };
    tokio::time::timeout(SEND_TIMEOUT, send_fut)
        .await
        .map_err(|_| "seqpacket send timed out".to_string())?
}

fn sendmsg_once(
    sock: BorrowedFd<'_>,
    iov: &[IoSlice<'_>],
    fds: &[BorrowedFd<'_>],
) -> io::Result<usize> {
    let mut cmsg_buf = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(8))];
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let flags = SendFlags::NOSIGNAL;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let flags = SendFlags::empty();

    loop {
        let mut anc = SendAncillaryBuffer::new(&mut cmsg_buf);
        if !fds.is_empty() && !anc.push(SendAncillaryMessage::ScmRights(fds)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("seqpacket SCM_RIGHTS exceeds 8-FD limit ({})", fds.len()),
            ));
        }
        match sendmsg(sock, iov, &mut anc, flags) {
            Ok(n) => return Ok(n),
            Err(rustix::io::Errno::INTR) => {}
            Err(err) => return Err(io::Error::from(err)),
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn recv_seqpacket_nonblocking(conn: &OwnedFd, buf: &mut [u8]) -> io::Result<(usize, Vec<OwnedFd>)> {
    use rustix::net::ReturnFlags;

    let mut cmsg_space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(8))];
    let mut iov = [IoSliceMut::new(buf)];
    let mut anc = RecvAncillaryBuffer::new(&mut cmsg_space);
    let msg =
        recvmsg(conn, &mut iov, &mut anc, RecvFlags::CMSG_CLOEXEC).map_err(io::Error::from)?;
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
            "seqpacket message or ancillary FD list truncated",
        ));
    }
    Ok((msg.bytes, fds))
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn configure_nonblock_cloexec(fd: &OwnedFd) -> Result<(), String> {
    use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
    use rustix::io::ioctl_fioclex;
    use rustix::net::sockopt::set_socket_nosigpipe;

    ioctl_fioclex(fd).map_err(|e| format!("FIOCLEX: {e}"))?;
    let cur = fcntl_getfl(fd).map_err(|e| format!("F_GETFL: {e}"))?;
    fcntl_setfl(fd, cur | OFlags::NONBLOCK).map_err(|e| format!("F_SETFL: {e}"))?;
    let _ = set_socket_nosigpipe(fd, true);
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
async fn read_stream_exact(
    async_conn: &AsyncFd<OwnedFd>,
    stop_rx: &mut watch::Receiver<bool>,
    dst: &mut [u8],
    fds_out: &mut Vec<OwnedFd>,
) -> Option<()> {
    let mut off = 0usize;
    while off < dst.len() {
        if *stop_rx.borrow() {
            return None;
        }
        let mut guard = tokio::select! {
            biased;
            _ = stop_rx.changed() => return None,
            ready = async_conn.readable() => ready.ok()?,
        };
        let slice = &mut dst[off..];
        match guard.try_io(|inner| recv_stream_chunk(inner.get_ref(), slice)) {
            Ok(Ok((0, _)) | Err(_)) => return None,
            Ok(Ok((n, chunk_fds))) => {
                off += n;
                fds_out.extend(chunk_fds);
            }
            Err(_would_block) => {}
        }
    }
    Some(())
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn recv_stream_chunk(conn: &OwnedFd, buf: &mut [u8]) -> io::Result<(usize, Vec<OwnedFd>)> {
    let mut cmsg_space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(8))];
    let mut iov = [IoSliceMut::new(buf)];
    let mut anc = RecvAncillaryBuffer::new(&mut cmsg_space);
    let msg = recvmsg(conn, &mut iov, &mut anc, RecvFlags::empty()).map_err(io::Error::from)?;
    let mut fds = Vec::new();
    for cmsg in anc.drain() {
        if let RecvAncillaryMessage::ScmRights(iter) = cmsg {
            fds.extend(iter);
        }
    }
    Ok((msg.bytes, fds))
}

#[cfg(test)]
pub fn connect_client(path: &Path) -> Result<OwnedFd, String> {
    use rustix::net::connect;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let fd = {
        use rustix::net::{SocketFlags, socket_with};
        socket_with(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )
        .map_err(|e| format!("client socket: {e}"))?
    };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let fd = {
        use rustix::net::socket;
        let sock = socket(AddressFamily::UNIX, SocketType::STREAM, None)
            .map_err(|e| format!("client socket: {e}"))?;
        let _ = rustix::io::ioctl_fioclex(&sock);
        let _ = rustix::net::sockopt::set_socket_nosigpipe(&sock, true);
        sock
    };
    let addr = SocketAddrUnix::new(path).map_err(|e| format!("client addr: {e}"))?;
    connect(&fd, &addr).map_err(|e| format!("client connect: {e}"))?;
    Ok(fd)
}

#[cfg(test)]
pub fn send_packet_blocking(
    sock: BorrowedFd<'_>,
    payload: &[u8],
    fds: &[BorrowedFd<'_>],
) -> Result<(), String> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let iov = [IoSlice::new(payload)];
        let _ = sendmsg_blocking_retry(sock, &iov, fds)?;
        Ok(())
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let len_hdr = (payload.len() as u32).to_le_bytes();
        let mut framed = Vec::with_capacity(4 + payload.len());
        framed.extend_from_slice(&len_hdr);
        framed.extend_from_slice(payload);
        let mut sent = 0usize;
        while sent < framed.len() {
            let chunk_fds = if sent == 0 { fds } else { &[] };
            let iov = [IoSlice::new(&framed[sent..])];
            let n = sendmsg_blocking_retry(sock, &iov, chunk_fds)?;
            if n == 0 {
                return Err("short unix sendmsg".into());
            }
            sent += n;
        }
        Ok(())
    }
}

#[cfg(test)]
fn sendmsg_blocking_retry(
    sock: BorrowedFd<'_>,
    iov: &[IoSlice<'_>],
    fds: &[BorrowedFd<'_>],
) -> Result<usize, String> {
    let mut retries = 0u32;
    loop {
        match sendmsg_once(sock, iov, fds) {
            Ok(n) => return Ok(n),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock && retries < 10 => {
                retries += 1;
                let mut pfds = [rustix::event::PollFd::new(
                    &sock,
                    rustix::event::PollFlags::OUT,
                )];
                let timeout = rustix::event::Timespec {
                    tv_sec: 0,
                    tv_nsec: 100_000_000,
                };
                if let Err(pe) = rustix::event::poll(&mut pfds, Some(&timeout))
                    && pe != rustix::io::Errno::INTR
                {
                    return Err(format!("seqpacket poll(POLLOUT): {pe}"));
                }
            }
            Err(err) => return Err(format!("seqpacket sendmsg: {err}")),
        }
    }
}

#[cfg(test)]
pub fn recv_packet_blocking(
    sock: BorrowedFd<'_>,
    buf: &mut [u8],
) -> Result<(usize, Vec<OwnedFd>), String> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let mut cmsg_space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(8))];
        let mut iov = [IoSliceMut::new(buf)];
        let mut anc = RecvAncillaryBuffer::new(&mut cmsg_space);
        let msg = recvmsg(sock, &mut iov, &mut anc, RecvFlags::CMSG_CLOEXEC)
            .map_err(|e| format!("client recvmsg: {e}"))?;
        let mut fds = Vec::new();
        for cmsg in anc.drain() {
            if let RecvAncillaryMessage::ScmRights(iter) = cmsg {
                fds.extend(iter);
            }
        }
        Ok((msg.bytes, fds))
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let mut len_buf = [0u8; 4];
        let mut fds = Vec::new();
        read_blocking_exact(sock, &mut len_buf, &mut fds)?;
        let n = u32::from_le_bytes(len_buf) as usize;
        if n > buf.len() {
            return Err(format!("packet length {n} exceeds buffer {}", buf.len()));
        }
        read_blocking_exact(sock, &mut buf[..n], &mut fds)?;
        Ok((n, fds))
    }
}

#[cfg(all(test, not(any(target_os = "linux", target_os = "android"))))]
fn read_blocking_exact(
    sock: BorrowedFd<'_>,
    dst: &mut [u8],
    fds_out: &mut Vec<OwnedFd>,
) -> Result<(), String> {
    let mut off = 0usize;
    while off < dst.len() {
        let mut cmsg_space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(8))];
        let mut iov = [IoSliceMut::new(&mut dst[off..])];
        let mut anc = RecvAncillaryBuffer::new(&mut cmsg_space);
        let msg = recvmsg(sock, &mut iov, &mut anc, RecvFlags::empty())
            .map_err(|e| format!("client recvmsg: {e}"))?;
        if msg.bytes == 0 {
            return Err("unexpected EOF".into());
        }
        off += msg.bytes;
        for cmsg in anc.drain() {
            if let RecvAncillaryMessage::ScmRights(iter) = cmsg {
                fds_out.extend(iter);
            }
        }
    }
    Ok(())
}
