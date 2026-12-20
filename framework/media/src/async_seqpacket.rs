//! Shared Tokio async `AF_UNIX` message-framed socket helpers (`SOCK_SEQPACKET` on Linux/Android,
//! length-prefixed `SOCK_STREAM` fallback on macOS host tests) with `SCM_RIGHTS` FD passing,
//! `SO_PEERCRED` owner resolution, and cooperative `SocketTask` lifecycle management.

use std::future::Future;
use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use log::warn;
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, recvmsg};
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::seqpacket::{
    MAX_SCM_RIGHTS_FDS, bind_seqpacket_listener, create_seqpacket_pair, sendmsg_eintr,
};
use asl_foundation::sync::MutexUnpoisonExt;

const SEND_TIMEOUT: Duration = Duration::from_secs(2);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

/// Managed background Tokio socket server task with cooperative stop signal, bounded graceful
/// shutdown, fallback abort when dropped inside a runtime, and socket-file cleanup.
pub struct SocketTask {
    label: &'static str,
    socket_path: PathBuf,
    stop_tx: watch::Sender<bool>,
    rt_handle: tokio::runtime::Handle,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl SocketTask {
    pub fn spawn<F>(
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

    pub async fn shutdown(&self) {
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

    pub fn stop(&self) {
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
pub fn register_fd(fd: OwnedFd, interest: Interest) -> io::Result<AsyncFd<OwnedFd>> {
    // SAFETY: Caller transfers exclusive ownership of a valid non-blocking `OwnedFd` to `AsyncFd`,
    // which deregisters it before closing the descriptor on drop.
    Ok(unsafe { AsyncFd::register_with_interest(fd, interest) }?)
}

/// Non-blocking `AF_UNIX` listener driven by Tokio's reactor.
pub struct AsyncSeqpacketListener(AsyncFd<OwnedFd>);

impl AsyncSeqpacketListener {
    pub fn new(listener: OwnedFd) -> io::Result<Self> {
        register_fd(listener, Interest::READABLE).map(Self)
    }

    pub async fn accept_next(&self) -> io::Result<OwnedFd> {
        loop {
            let mut guard = self.0.readable().await?;
            match guard.try_io(|inner| accept_nonblocking(inner.get_ref())) {
                Ok(result) => return result,
                Err(_would_block) => {}
            }
        }
    }
}

/// Sets `O_NONBLOCK` on `fd`.
pub fn set_nonblocking(fd: BorrowedFd<'_>) -> io::Result<()> {
    let cur = fcntl_getfl(fd).map_err(io::Error::from)?;
    fcntl_setfl(fd, cur | OFlags::NONBLOCK).map_err(io::Error::from)
}

/// Creates parent directories if needed and binds a non-blocking `AF_UNIX` `SOCK_SEQPACKET`
/// listener (with `SOCK_STREAM` fallback on macOS).
pub fn bind_async_listener(path: &Path) -> Result<OwnedFd, String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create socket dir {}: {e}", parent.display()))?;
    }
    let fd = bind_seqpacket_listener(path)
        .map_err(|e| format!("bind listener {}: {e}", path.display()))?;
    set_nonblocking(fd.as_fd()).map_err(|e| format!("set nonblocking {}: {e}", path.display()))?;
    Ok(fd)
}

/// Creates a connected pair of non-blocking `AF_UNIX` `SOCK_SEQPACKET` sockets (`SOCK_STREAM`
/// fallback on macOS).
pub fn create_async_socketpair() -> Result<(OwnedFd, OwnedFd), String> {
    let (a, b) = create_seqpacket_pair().map_err(|e| format!("socketpair: {e}"))?;
    set_nonblocking(a.as_fd()).map_err(|e| format!("set nonblocking socketpair a: {e}"))?;
    set_nonblocking(b.as_fd()).map_err(|e| format!("set nonblocking socketpair b: {e}"))?;
    Ok((a, b))
}

/// Accepts one connection from a non-blocking listener with `FD_CLOEXEC | O_NONBLOCK`.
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
        rustix::io::ioctl_fioclex(&conn).map_err(io::Error::from)?;
        set_nonblocking(conn.as_fd())?;
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "netbsd"
        ))]
        let _ = rustix::net::sockopt::set_socket_nosigpipe(&conn, true);
        Ok(conn)
    }
}

/// Resolves the peer's process owner ID (`SO_PEERCRED.pid` on Linux/Android), falling back to
/// `fallback_conn_id` if unavailable.
pub fn peer_owner_id(fd: BorrowedFd<'_>, fallback_conn_id: u64) -> u64 {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        rustix::net::sockopt::socket_peercred(fd).map_or(fallback_conn_id, |cred| {
            u64::from(cred.pid.as_raw_nonzero().get() as u32)
        })
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = (fd, fallback_conn_id);
        u64::from(std::process::id())
    }
}

/// Receives one framed packet plus optional `SCM_RIGHTS` FDs asynchronously, returning `None` on
/// clean EOF, socket error, or stop signal.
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

/// Sends one framed packet plus optional `SCM_RIGHTS` FDs asynchronously with bounded timeout.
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
            match guard.try_io(|inner| sendmsg_eintr(inner.get_ref().as_fd(), &iov, fds)) {
                Ok(Ok(_)) => return Ok(()),
                Ok(Err(err)) => return Err(format!("seqpacket sendmsg: {err}")),
                Err(_would_block) => {}
            }
        }
    };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let send_fut = async {
        let len_hdr = u32::try_from(payload.len())
            .map_err(|_| "seqpacket payload exceeds u32".to_owned())?
            .to_le_bytes();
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
            match guard.try_io(|inner| sendmsg_eintr(inner.get_ref().as_fd(), &iov, chunk_fds)) {
                Ok(Ok(0)) => return Err("short unix sendmsg".to_owned()),
                Ok(Ok(n)) => sent += n,
                Ok(Err(err)) => return Err(format!("seqpacket sendmsg: {err}")),
                Err(_would_block) => {}
            }
        }
        Ok(())
    };
    tokio::time::timeout(SEND_TIMEOUT, send_fut)
        .await
        .map_err(|_| "seqpacket send timed out".to_owned())?
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn recv_seqpacket_nonblocking(conn: &OwnedFd, buf: &mut [u8]) -> io::Result<(usize, Vec<OwnedFd>)> {
    use rustix::net::ReturnFlags;

    let mut cmsg_space =
        [MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(MAX_SCM_RIGHTS_FDS))];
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
    let mut cmsg_space =
        [MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(MAX_SCM_RIGHTS_FDS))];
    let mut iov = [IoSliceMut::new(buf)];
    let mut anc = RecvAncillaryBuffer::new(&mut cmsg_space);
    let msg = recvmsg(conn, &mut iov, &mut anc, RecvFlags::empty()).map_err(io::Error::from)?;
    let mut fds = Vec::new();
    for cmsg in anc.drain() {
        if let RecvAncillaryMessage::ScmRights(iter) = cmsg {
            for fd in iter {
                let _ = rustix::io::ioctl_fioclex(&fd);
                fds.push(fd);
            }
        }
    }
    Ok((msg.bytes, fds))
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsFd;
    use std::sync::atomic::{AtomicU64, Ordering};

    use rustix::pipe::pipe;
    use tokio::io::Interest;
    use tokio::sync::watch;

    use crate::seqpacket::{connect_seqpacket, recv_seqpacket_with_fds, send_seqpacket_with_fds};

    use super::{
        AsyncSeqpacketListener, bind_async_listener, recv_packet_async, register_fd,
        send_packet_async,
    };

    #[tokio::test(flavor = "current_thread")]
    async fn async_seqpacket_roundtrips_payload_and_scm_rights_fd() {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "asl-media-async-seqpkt-{}-{id}.sock",
            std::process::id()
        ));

        let listener =
            AsyncSeqpacketListener::new(bind_async_listener(&path).expect("bind")).expect("wrap");

        let client_path = path.clone();
        let client_task = tokio::task::spawn_blocking(move || {
            let client = connect_seqpacket(&client_path).expect("connect");
            let (pr, pw) = pipe().expect("pipe");
            rustix::io::write(&pw, b"hello").expect("write");
            send_seqpacket_with_fds(client.as_fd(), b"ping", &[pr.as_fd()]).expect("send");
            let mut reply = [0u8; 32];
            let (n, rfds) = recv_seqpacket_with_fds(client.as_fd(), &mut reply, 2).expect("recv");
            assert_eq!(&reply[..n], b"pong");
            assert!(rfds.is_empty());
        });

        let server_fd = listener.accept_next().await.expect("accept");
        let async_conn =
            register_fd(server_fd, Interest::READABLE | Interest::WRITABLE).expect("register_fd");
        let (_stop_tx, mut stop_rx) = watch::channel(false);
        let mut buf = [0u8; 64];
        let (n, fds) = recv_packet_async(&async_conn, &mut stop_rx, &mut buf)
            .await
            .expect("recv");
        assert_eq!(&buf[..n], b"ping");
        assert_eq!(fds.len(), 1);
        let mut pipe_buf = [0u8; 5];
        let got = rustix::io::read(&fds[0], &mut pipe_buf).expect("read pipe");
        assert_eq!(&pipe_buf[..got], b"hello");

        send_packet_async(&async_conn, b"pong", &[])
            .await
            .expect("send pong");
        client_task.await.expect("client task");
        let _ = std::fs::remove_file(&path);
    }
}
