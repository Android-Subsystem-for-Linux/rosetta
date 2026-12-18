//! Host evdev input hub (`<socketDir>/input`, `AF_UNIX` + `SOCK_SEQPACKET`).
//!
//! Accepts Sentry's `/dev/input/event0..3` client on `<socketDir>/input` and receives direct
//! `SOCK_SEQPACKET` packets from `:app`'s native `GameActivity` input engine via
//! `open_channel()` — forwarding evdev batches (`dev_idx 0..=3`) straight to Sentry with zero
//! re-encoding and routing IME commits (`dev_idx == 0xFE`) directly to `AgentBridge`.

use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use log::{info, warn};
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};
use tokio::task::JoinHandle;

use crate::seqpacket::{
    accept_nonblocking, bind_listener, create_socketpair, recv_packet_async, send_packet_async,
};

pub use asl_abi_input::{
    DEV_ABS_MOUSE as INPUT_DEV_ABS_MOUSE, DEV_GEOMETRY as INPUT_DEV_GEOMETRY,
    DEV_IME_COMMIT as INPUT_DEV_IME_COMMIT, DEV_KEYBOARD as INPUT_DEV_KEYBOARD,
    DEV_REL_MOUSE as INPUT_DEV_REL_MOUSE, DEV_TOUCH as INPUT_DEV_TOUCH,
};
use asl_abi_input::{
    GEOMETRY_PACKET_BYTES, IME_FLAG_CLEAR_PREEDIT, IME_HEADER_BYTES, PACKET_HEADER_BYTES,
};

const CHANNEL_BUF_BYTES: usize = 16 * 1024;
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

pub type ImeCommitFn = Arc<dyn Fn(String, String, bool, i32, i32) + Send + Sync>;
pub type InputActivityFn = Arc<dyn Fn() + Send + Sync>;

struct HubInner {
    active_conn: Option<Arc<AsyncFd<OwnedFd>>>,
    geometry_mm: Option<(u32, u32)>,
}

pub struct InputHub {
    socket_path: PathBuf,
    inner: Arc<Mutex<HubInner>>,
    tx: mpsc::UnboundedSender<Vec<u8>>,
    channel_tx: mpsc::UnboundedSender<OwnedFd>,
    stop_tx: watch::Sender<bool>,
    rt_handle: tokio::runtime::Handle,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl InputHub {
    pub fn start(
        socket_path: PathBuf,
        on_ime_commit: ImeCommitFn,
        on_input_activity: Option<InputActivityFn>,
        handle: &tokio::runtime::Handle,
    ) -> Result<Self, String> {
        let listener = bind_listener(&socket_path)?;
        let inner = Arc::new(Mutex::new(HubInner {
            active_conn: None,
            geometry_mm: None,
        }));
        let (tx, rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (channel_tx, channel_rx) = mpsc::unbounded_channel::<OwnedFd>();
        let (stop_tx, stop_rx) = watch::channel(false);

        let inner_task = Arc::clone(&inner);
        let task = handle.spawn(run_input_hub(
            listener,
            inner_task,
            on_ime_commit,
            on_input_activity,
            rx,
            channel_rx,
            stop_rx,
        ));
        info!("InputHub listening on {}", socket_path.display());

        Ok(Self {
            socket_path,
            inner,
            tx,
            channel_tx,
            stop_tx,
            rt_handle: handle.clone(),
            task: Mutex::new(Some(task)),
        })
    }

    /// Creates a `SOCK_SEQPACKET` pair, installs the server half in `InputHub` (replacing any
    /// previous `:app` client), and returns the client FD for `:app`'s native `GameActivity`.
    pub fn open_channel(&self) -> Result<OwnedFd, String> {
        let (server_fd, client_fd) = create_socketpair()?;
        self.channel_tx
            .send(server_fd)
            .map_err(|_| "InputHub is closed".to_string())?;
        Ok(client_fd)
    }

    /// Updates touchscreen physical dimensions (mm) and pushes a geometry packet if connected.
    pub fn update_geometry_mm(&self, width_mm: u32, height_mm: u32) {
        if width_mm == 0 || height_mm == 0 {
            return;
        }
        {
            let mut st = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if st.geometry_mm == Some((width_mm, height_mm)) {
                return;
            }
            st.geometry_mm = Some((width_mm, height_mm));
        }
        let _ = self.tx.send(encode_geometry_packet(width_mm, height_mm));
    }

    pub async fn shutdown(&self) {
        let _ = self.stop_tx.send(true);
        let handle = self
            .task
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(mut handle) = handle
            && tokio::time::timeout(SHUTDOWN_TIMEOUT, &mut handle)
                .await
                .is_err()
        {
            warn!("InputHub shutdown timed out; aborting task");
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
        if let Some(handle) = self
            .task
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            handle.abort();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

impl Drop for InputHub {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn encode_geometry_packet(width_mm: u32, height_mm: u32) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(GEOMETRY_PACKET_BYTES);
    pkt.extend_from_slice(&[INPUT_DEV_GEOMETRY, 0, 0, 0]);
    pkt.extend_from_slice(&width_mm.to_le_bytes());
    pkt.extend_from_slice(&height_mm.to_le_bytes());
    pkt
}

/// Decodes a `dev_idx == 0xFE` IME commit packet sent over the direct `SOCK_SEQPACKET` channel.
pub fn decode_ime_commit_packet(pkt: &[u8]) -> Option<(String, String, bool, i32, i32)> {
    if pkt.len() < IME_HEADER_BYTES || pkt[0] != INPUT_DEV_IME_COMMIT {
        return None;
    }
    let clear_preedit = (pkt[1] & IME_FLAG_CLEAR_PREEDIT) != 0;
    let delete_before = i32::from_le_bytes(pkt[4..8].try_into().ok()?);
    let delete_after = i32::from_le_bytes(pkt[8..12].try_into().ok()?);
    let preedit_len = u32::from_le_bytes(pkt[12..16].try_into().ok()?) as usize;
    let commit_len = u32::from_le_bytes(pkt[16..20].try_into().ok()?) as usize;
    let payload_end = IME_HEADER_BYTES
        .checked_add(preedit_len)?
        .checked_add(commit_len)?;
    if payload_end > pkt.len() {
        return None;
    }
    let preedit_end = IME_HEADER_BYTES + preedit_len;
    let preedit = std::str::from_utf8(&pkt[IME_HEADER_BYTES..preedit_end])
        .ok()?
        .to_owned();
    let commit = std::str::from_utf8(&pkt[preedit_end..payload_end])
        .ok()?
        .to_owned();
    Some((preedit, commit, clear_preedit, delete_before, delete_after))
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
    // SAFETY: `listener` is a valid non-blocking `OwnedFd` exclusively owned by `AsyncFd`.
    let async_listener =
        match unsafe { AsyncFd::register_with_interest(listener, Interest::READABLE) } {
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
            ready = async_listener.readable() => {
                let Ok(mut guard) = ready else { break };
                match guard.try_io(|inner_fd| accept_nonblocking(inner_fd.get_ref())) {
                    Ok(Ok(conn)) => {
                        // SAFETY: `conn` is a valid non-blocking `OwnedFd` exclusively owned by `AsyncFd`.
                        let async_conn = match unsafe {
                            AsyncFd::register_with_interest(conn, Interest::WRITABLE)
                        } {
                            Ok(fd) => Arc::new(fd),
                            Err(err) => {
                                warn!("InputHub AsyncFd(client) failed: {err}");
                                continue;
                            }
                        };
                        let geom = {
                            let mut st = inner
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            st.active_conn = Some(async_conn);
                            st.geometry_mm
                        };
                        if let Some((w_mm, h_mm)) = geom {
                            let pkt = encode_geometry_packet(w_mm, h_mm);
                            flush_packet(&inner, &send_lock, &pkt).await;
                        }
                    }
                    Ok(Err(err)) => {
                        warn!("InputHub accept failed: {err}");
                        break;
                    }
                    Err(_would_block) => {}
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
    inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .active_conn = None;
}

async fn run_app_channel(
    server_fd: OwnedFd,
    inner: Arc<Mutex<HubInner>>,
    send_lock: Arc<AsyncMutex<()>>,
    on_ime_commit: ImeCommitFn,
    on_input_activity: Option<InputActivityFn>,
    mut stop_rx: watch::Receiver<bool>,
) {
    // SAFETY: `server_fd` is a valid non-blocking `OwnedFd` exclusively owned by `AsyncFd`.
    let async_fd = match unsafe { AsyncFd::register_with_interest(server_fd, Interest::READABLE) } {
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
        } else if pkt[0] <= INPUT_DEV_ABS_MOUSE {
            if let Some(cb) = &on_input_activity {
                cb();
            }
            flush_packet(&inner, &send_lock, pkt).await;
        }
    }
}

async fn flush_packet(inner: &Mutex<HubInner>, send_lock: &AsyncMutex<()>, pkt: &[u8]) {
    let conn = inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .active_conn
        .clone();
    let Some(conn) = conn else {
        return;
    };
    let _send_guard = send_lock.lock().await;
    if let Err(err) = send_packet_async(&conn, pkt, &[]).await {
        warn!("InputHub send failed, dropping stale client: {err}");
        let mut st = inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if st
            .active_conn
            .as_ref()
            .is_some_and(|cur| Arc::ptr_eq(cur, &conn))
        {
            st.active_conn = None;
        }
    }
}
