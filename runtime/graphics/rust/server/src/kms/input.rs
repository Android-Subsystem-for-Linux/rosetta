//! Host evdev input hub (`<socketDir>/input`, `AF_UNIX` + `SOCK_SEQPACKET`).
//!
//! Accepts Sentry's `/dev/input/event0..5` client on `<socketDir>/input` and receives direct
//! `SOCK_SEQPACKET` packets from the display client's native `GameActivity` input engine via
//! `open_channel()` — forwarding evdev batches (`dev_idx 0..=5`) straight to Sentry with zero
//! re-encoding, caching per-device `GeometryPacket`s (`dev_idx == 0xFF`) keyed by
//! `target_dev_idx` for reconnect replay, and routing IME commits (`dev_idx == 0xFE`) directly
//! to `AgentBridge`.

use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use log::{info, warn};
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};
use tokio::task::JoinHandle;
use zerocopy::{FromBytes, IntoBytes};

use crate::util::MutexUnpoisonExt;
use asl_media::async_seqpacket::{
    AsyncSeqpacketListener, SocketTask, bind_async_listener, create_async_socketpair,
    recv_packet_async, register_fd, send_packet_async,
};

pub use asl_abi_input::{
    DEV_ABS_MOUSE as INPUT_DEV_ABS_MOUSE, DEV_GEOMETRY as INPUT_DEV_GEOMETRY,
    DEV_GRAPHICS_TABLET as INPUT_DEV_GRAPHICS_TABLET, DEV_IME_COMMIT as INPUT_DEV_IME_COMMIT,
    DEV_KEYBOARD as INPUT_DEV_KEYBOARD, DEV_REL_MOUSE as INPUT_DEV_REL_MOUSE,
    DEV_STYLUS as INPUT_DEV_STYLUS, DEV_TOUCH as INPUT_DEV_TOUCH, NUM_DEVICES as INPUT_NUM_DEVICES,
};
use asl_abi_input::{
    GeometryPacket, IME_FLAG_CLEAR_PREEDIT, ImeCommitHeader, NUM_DEVICES, PACKET_HEADER_BYTES,
};

const CHANNEL_BUF_BYTES: usize = 16 * 1024;

pub type ImeCommitFn = Arc<dyn Fn(String, String, bool, i32, i32) + Send + Sync>;
pub type InputActivityFn = Arc<dyn Fn() + Send + Sync>;

struct HubInner {
    active_conn: Option<Arc<AsyncFd<OwnedFd>>>,
    geometry_mm: [Option<(u32, u32)>; NUM_DEVICES],
}

pub struct InputHub {
    inner: Arc<Mutex<HubInner>>,
    tx: mpsc::UnboundedSender<Vec<u8>>,
    channel_tx: mpsc::UnboundedSender<OwnedFd>,
    task: SocketTask,
}

impl InputHub {
    pub fn start(
        socket_path: PathBuf,
        on_ime_commit: ImeCommitFn,
        on_input_activity: Option<InputActivityFn>,
        handle: &tokio::runtime::Handle,
    ) -> Result<Self, String> {
        let listener = bind_async_listener(&socket_path)?;
        let inner = Arc::new(Mutex::new(HubInner {
            active_conn: None,
            geometry_mm: [None; NUM_DEVICES],
        }));
        let (tx, rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (channel_tx, channel_rx) = mpsc::unbounded_channel::<OwnedFd>();

        let inner_task = Arc::clone(&inner);
        info!("InputHub listening on {}", socket_path.display());
        let task = SocketTask::spawn("InputHub", socket_path, handle, |stop_rx| {
            run_input_hub(
                listener,
                inner_task,
                on_ime_commit,
                on_input_activity,
                rx,
                channel_rx,
                stop_rx,
            )
        });

        Ok(Self {
            inner,
            tx,
            channel_tx,
            task,
        })
    }

    /// Creates a `SOCK_SEQPACKET` pair, installs the server half in `InputHub` (replacing any
    /// previous client), and returns the client FD for `runtime/graphics/rust/client`'s `GameActivity`.
    pub fn open_channel(&self) -> Result<OwnedFd, String> {
        let (server_fd, client_fd) = create_async_socketpair()?;
        self.channel_tx
            .send(server_fd)
            .map_err(|_| "InputHub is closed".to_string())?;
        Ok(client_fd)
    }

    /// Updates a specific device's physical dimensions (mm), caching them per `target_dev_idx`
    /// for Sentry reconnect replay and pushing a `GeometryPacket` immediately if connected.
    pub fn update_geometry_mm(&self, target_dev_idx: u8, width_mm: u32, height_mm: u32) {
        let idx = usize::from(target_dev_idx);
        if idx >= NUM_DEVICES || width_mm == 0 || height_mm == 0 {
            return;
        }
        {
            let mut st = self.inner.lock_unpoison();
            if st.geometry_mm[idx] == Some((width_mm, height_mm)) {
                return;
            }
            st.geometry_mm[idx] = Some((width_mm, height_mm));
        }
        let _ = self
            .tx
            .send(encode_geometry_packet(target_dev_idx, width_mm, height_mm));
    }

    pub async fn shutdown(&self) {
        self.task.shutdown().await;
    }

    pub fn stop(&self) {
        self.task.stop();
    }
}

pub fn encode_geometry_packet(target_dev_idx: u8, width_mm: u32, height_mm: u32) -> Vec<u8> {
    GeometryPacket {
        dev_idx: INPUT_DEV_GEOMETRY,
        target_dev_idx,
        reserved: [0; 2],
        width_mm,
        height_mm,
    }
    .as_bytes()
    .to_vec()
}

/// Decodes a `dev_idx == 0xFE` IME commit packet sent over the direct `SOCK_SEQPACKET` channel.
pub fn decode_ime_commit_packet(pkt: &[u8]) -> Option<(String, String, bool, i32, i32)> {
    let (hdr, rest) = ImeCommitHeader::read_from_prefix(pkt).ok()?;
    if hdr.dev_idx != INPUT_DEV_IME_COMMIT {
        return None;
    }
    let (preedit_bytes, after_preedit) = rest.split_at_checked(hdr.preedit_len as usize)?;
    let commit_bytes = after_preedit.get(..hdr.commit_len as usize)?;
    let preedit = std::str::from_utf8(preedit_bytes).ok()?.to_owned();
    let commit = std::str::from_utf8(commit_bytes).ok()?.to_owned();
    Some((
        preedit,
        commit,
        (hdr.flags & IME_FLAG_CLEAR_PREEDIT) != 0,
        hdr.delete_before,
        hdr.delete_after,
    ))
}

async fn run_input_hub(
    listener: OwnedFd,
    inner: Arc<Mutex<HubInner>>,
    on_ime_commit: ImeCommitFn,
    on_input_activity: Option<InputActivityFn>,
    mut rx: mpsc::UnboundedReceiver<Vec<u8>>,
    mut channel_rx: mpsc::UnboundedReceiver<OwnedFd>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let async_listener = match AsyncSeqpacketListener::new(listener) {
        Ok(fd) => fd,
        Err(err) => {
            warn!("InputHub AsyncFd(listener) failed: {err}");
            return;
        }
    };

    let send_lock = Arc::new(AsyncMutex::new(()));
    let mut channel_task: Option<JoinHandle<()>> = None;

    while !*stop_rx.borrow() {
        tokio::select! {
            biased;
            _ = stop_rx.changed() => break,
            accepted = async_listener.accept_next() => {
                match accepted {
                    Ok(conn) => {
                        let async_conn = match register_fd(conn, Interest::WRITABLE) {
                            Ok(fd) => Arc::new(fd),
                            Err(err) => {
                                warn!("InputHub AsyncFd(client) failed: {err}");
                                continue;
                            }
                        };
                        let geoms = {
                            let mut st = inner.lock_unpoison();
                            st.active_conn = Some(async_conn);
                            st.geometry_mm
                        };
                        for (dev_idx, entry) in geoms.into_iter().enumerate() {
                            if let Some((w_mm, h_mm)) = entry {
                                let pkt = encode_geometry_packet(dev_idx as u8, w_mm, h_mm);
                                flush_packet(&inner, &send_lock, &pkt).await;
                            }
                        }
                    }
                    Err(err) => {
                        warn!("InputHub accept failed: {err}");
                        break;
                    }
                }
            }
            maybe_channel = channel_rx.recv() => {
                let Some(server_fd) = maybe_channel else { break };
                if let Some(prev) = channel_task.take() {
                    prev.abort();
                    let _ = prev.await;
                }
                channel_task = Some(tokio::spawn(run_app_channel(
                    server_fd,
                    Arc::clone(&inner),
                    Arc::clone(&send_lock),
                    Arc::clone(&on_ime_commit),
                    on_input_activity.as_ref().map(Arc::clone),
                    stop_rx.clone(),
                )));
            }
            maybe_pkt = rx.recv() => {
                let Some(pkt) = maybe_pkt else { break };
                flush_packet(&inner, &send_lock, &pkt).await;
            }
        }
    }

    if let Some(mut prev) = channel_task.take()
        && tokio::time::timeout(Duration::from_millis(500), &mut prev)
            .await
            .is_err()
    {
        prev.abort();
        let _ = prev.await;
    }
    inner.lock_unpoison().active_conn = None;
}

async fn run_app_channel(
    server_fd: OwnedFd,
    inner: Arc<Mutex<HubInner>>,
    send_lock: Arc<AsyncMutex<()>>,
    on_ime_commit: ImeCommitFn,
    on_input_activity: Option<InputActivityFn>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let async_fd = match register_fd(server_fd, Interest::READABLE) {
        Ok(fd) => fd,
        Err(err) => {
            warn!("InputHub AsyncFd(app_channel) failed: {err}");
            return;
        }
    };
    let mut buf = vec![0u8; CHANNEL_BUF_BYTES];
    while let Some((n, _fds)) = recv_packet_async(&async_fd, &mut stop_rx, &mut buf).await {
        if n < PACKET_HEADER_BYTES {
            continue;
        }
        let pkt = &buf[..n];
        if pkt[0] == INPUT_DEV_IME_COMMIT {
            if let Some((preedit, commit, clear_preedit, del_before, del_after)) =
                decode_ime_commit_packet(pkt)
            {
                if let Some(cb) = &on_input_activity {
                    cb();
                }
                on_ime_commit(preedit, commit, clear_preedit, del_before, del_after);
            } else {
                warn!("InputHub ignored malformed IME commit packet ({n} bytes)");
            }
        } else if pkt[0] == INPUT_DEV_GEOMETRY {
            if let Ok(geom) = GeometryPacket::read_from_bytes(pkt)
                && usize::from(geom.target_dev_idx) < NUM_DEVICES
                && geom.width_mm > 0
                && geom.height_mm > 0
            {
                let changed = {
                    let mut st = inner.lock_unpoison();
                    let slot = &mut st.geometry_mm[usize::from(geom.target_dev_idx)];
                    let next = Some((geom.width_mm, geom.height_mm));
                    if *slot == next {
                        false
                    } else {
                        *slot = next;
                        true
                    }
                };
                if changed {
                    flush_packet(&inner, &send_lock, pkt).await;
                }
            } else {
                warn!("InputHub ignored malformed geometry packet ({n} bytes)");
            }
        } else if usize::from(pkt[0]) < NUM_DEVICES {
            if let Some(cb) = &on_input_activity {
                cb();
            }
            flush_packet(&inner, &send_lock, pkt).await;
        }
    }
}

async fn flush_packet(inner: &Mutex<HubInner>, send_lock: &AsyncMutex<()>, pkt: &[u8]) {
    let conn = inner.lock_unpoison().active_conn.clone();
    let Some(conn) = conn else {
        return;
    };
    let _send_guard = send_lock.lock().await;
    if let Err(err) = send_packet_async(&conn, pkt, &[]).await {
        warn!("InputHub send failed, dropping stale client: {err}");
        let mut st = inner.lock_unpoison();
        if st
            .active_conn
            .as_ref()
            .is_some_and(|cur| Arc::ptr_eq(cur, &conn))
        {
            st.active_conn = None;
        }
    }
}
