//! `socketpair(AF_UNIX, SOCK_SEQPACKET)` creation and Tokio async packet pumps for
//! MGMT, SDP, and RFCOMM/LE-CoC stream relays.

use std::{
    io::{self, IoSliceMut},
    os::fd::{AsFd, OwnedFd},
    sync::Arc,
};

use rustix::{
    fs::{OFlags, fcntl_getfl, fcntl_setfl},
    net::{
        AddressFamily, RecvAncillaryBuffer, RecvFlags, SendFlags, SocketFlags, SocketType, recvmsg,
        send, socketpair,
    },
};
use tokio::{
    io::{Interest, unix::AsyncFd},
    sync::{mpsc, watch},
    task::JoinHandle,
};

use crate::{
    mgmt::handle_mgmt_command,
    sdp::SdpResponder,
    server::BluetoothServer,
    session::{ActiveRelay, MgmtReceiver, SessionState, StreamRelay, mgmt_channel},
    types::lock_unpoison,
};

pub const MAX_SEQPACKET_SIZE: usize = 64 * 1024;

/// Creates an `AF_UNIX` `SOCK_SEQPACKET | SOCK_CLOEXEC` pair `(host_fd, guest_fd)`.
pub fn seqpacket_pair() -> io::Result<(OwnedFd, OwnedFd)> {
    let (host, guest) = socketpair(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )
    .map_err(io::Error::from)?;
    Ok((host, guest))
}

fn register_async_fd(fd: OwnedFd, interest: Interest) -> io::Result<AsyncFd<OwnedFd>> {
    let flags = fcntl_getfl(&fd).map_err(io::Error::from)?;
    fcntl_setfl(&fd, flags | OFlags::NONBLOCK).map_err(io::Error::from)?;
    // SAFETY: `fd` is owned and stays valid for the lifetime of `AsyncFd<OwnedFd>`.
    Ok(unsafe { AsyncFd::register_with_interest(fd, interest) }?)
}

async fn recv_seq(
    fd: &AsyncFd<OwnedFd>,
    stop_rx: &mut watch::Receiver<bool>,
    buf: &mut [u8],
) -> Option<usize> {
    loop {
        let mut guard = tokio::select! {
            biased;
            _ = stop_rx.changed() => return None,
            res = fd.readable() => res.ok()?,
        };
        let mut iov = [IoSliceMut::new(buf)];
        let mut anc = RecvAncillaryBuffer::default();
        match recvmsg(fd.as_fd(), &mut iov, &mut anc, RecvFlags::empty()) {
            Ok(msg) if msg.bytes > 0 => return Some(msg.bytes),
            Err(rustix::io::Errno::AGAIN) => guard.clear_ready(),
            Err(rustix::io::Errno::INTR) => {}
            Ok(_) | Err(_) => return None,
        }
    }
}

async fn send_seq(fd: &AsyncFd<OwnedFd>, data: &[u8]) -> bool {
    loop {
        let Ok(mut guard) = fd.writable().await else {
            return false;
        };
        match send(fd.as_fd(), data, SendFlags::NOSIGNAL) {
            Ok(_) => return true,
            Err(rustix::io::Errno::AGAIN) => guard.clear_ready(),
            Err(rustix::io::Errno::INTR) => {}
            Err(_) => return false,
        }
    }
}

enum PacketSource {
    Mgmt(MgmtReceiver),
    Stream(mpsc::Receiver<Vec<u8>>),
}

impl PacketSource {
    async fn next(&mut self) -> Option<Vec<u8>> {
        match self {
            Self::Mgmt(rx) => rx.next_frame().await,
            Self::Stream(rx) => rx.recv().await,
        }
    }
}

fn spawn_writer(
    fd: Arc<AsyncFd<OwnedFd>>,
    mut stop_rx: watch::Receiver<bool>,
    mut source: PacketSource,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let frame = tokio::select! {
                biased;
                _ = stop_rx.changed() => break,
                next = source.next() => match next {
                    Some(f) => f,
                    None => break,
                },
            };
            if !send_seq(&fd, &frame).await {
                break;
            }
        }
    })
}

pub fn spawn_mgmt_pump(
    host_fd: OwnedFd,
    mut stop_rx: watch::Receiver<bool>,
    server: Arc<BluetoothServer>,
    session: Arc<SessionState>,
) -> io::Result<()> {
    let async_fd = Arc::new(register_async_fd(
        host_fd,
        Interest::READABLE | Interest::WRITABLE,
    )?);
    let mgmt_id = server.alloc_id();
    let (mgmt_tx, mgmt_rx) = mgmt_channel();
    lock_unpoison(&session.inner)
        .mgmt_senders
        .insert(mgmt_id, mgmt_tx.clone());

    let rt = server.rt().clone();
    rt.spawn(async move {
        let writer = spawn_writer(
            Arc::clone(&async_fd),
            stop_rx.clone(),
            PacketSource::Mgmt(mgmt_rx),
        );
        let mut buf = vec![0u8; MAX_SEQPACKET_SIZE];
        while let Some(n) = recv_seq(&async_fd, &mut stop_rx, &mut buf).await {
            if let Some(reply) = handle_mgmt_command(&server, &session, &buf[..n]).await {
                mgmt_tx.send_critical(reply);
            }
        }
        lock_unpoison(&session.inner).mgmt_senders.remove(&mgmt_id);
        writer.abort();
    });
    Ok(())
}

pub fn spawn_sdp_pump(
    host_fd: OwnedFd,
    mut stop_rx: watch::Receiver<bool>,
    server: &BluetoothServer,
    mut responder: SdpResponder,
) -> io::Result<()> {
    let async_fd = register_async_fd(host_fd, Interest::READABLE | Interest::WRITABLE)?;
    let rt = server.rt().clone();
    rt.spawn(async move {
        let mut buf = vec![0u8; 4096];
        while let Some(n) = recv_seq(&async_fd, &mut stop_rx, &mut buf).await {
            if !send_seq(&async_fd, &responder.handle_pdu(&buf[..n])).await {
                break;
            }
        }
    });
    Ok(())
}

pub fn spawn_stream_pump(
    host_fd: OwnedFd,
    mut stop_rx: watch::Receiver<bool>,
    server: &BluetoothServer,
    session: Arc<SessionState>,
    relay: Arc<StreamRelay>,
    peer_bdaddr: [u8; 6],
    peer_addr_type: u8,
) -> io::Result<()> {
    let async_fd = Arc::new(register_async_fd(
        host_fd,
        Interest::READABLE | Interest::WRITABLE,
    )?);
    let relay_id = server.alloc_id();
    lock_unpoison(&session.inner).active_relays.insert(
        relay_id,
        ActiveRelay {
            peer_bdaddr,
            peer_addr_type,
            relay: Arc::clone(&relay),
        },
    );
    session.record_connection(peer_bdaddr, peer_addr_type, true);

    let rt = server.rt().clone();
    rt.spawn(async move {
        if let Some(from_host_rx) = relay.take_from_host_rx() {
            let mut writer = spawn_writer(
                Arc::clone(&async_fd),
                stop_rx.clone(),
                PacketSource::Stream(from_host_rx),
            );
            let mut writer_done = false;
            let mut buf = vec![0u8; MAX_SEQPACKET_SIZE];
            loop {
                tokio::select! {
                    biased;
                    // Exit promptly when the host/remote peer closes `from_host_tx` (after
                    // draining any buffered frames) so `async_fd` closes and guest observes EOF.
                    _ = &mut writer => {
                        writer_done = true;
                        break;
                    }
                    maybe_n = recv_seq(&async_fd, &mut stop_rx, &mut buf) => match maybe_n {
                        Some(n) => {
                            if !relay.push_from_guest(buf[..n].to_vec()).await {
                                break;
                            }
                        }
                        None => break,
                    },
                }
            }
            if !writer_done {
                writer.abort();
                let _ = writer.await;
            }
        }
        lock_unpoison(&session.inner)
            .active_relays
            .remove(&relay_id);
        relay.close();
        session.record_connection(peer_bdaddr, peer_addr_type, false);
        drop(async_fd);
    });
    Ok(())
}
