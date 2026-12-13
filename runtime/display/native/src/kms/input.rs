//! Host evdev input hub (`<socketDir>/input`, `AF_UNIX` + `SOCK_SEQPACKET`).
//!
//! Forwards device-tagged 64-bit `struct input_event` batches from Kotlin `DisplayInputBridge`
//! straight to Sentry's `/dev/input/event0..3` driver, and pushes touchscreen physical dimensions
//! (`dev_idx == 0xFF`) on connect and display geometry changes.

use std::os::fd::{AsFd, OwnedFd};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use log::{info, warn};
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use super::seqpacket::{accept_nonblocking, bind_listener, send_packet};

pub const INPUT_DEV_TOUCH: u8 = 0;
pub const INPUT_DEV_KEYBOARD: u8 = 1;
pub const INPUT_DEV_REL_MOUSE: u8 = 2;
pub const INPUT_DEV_ABS_MOUSE: u8 = 3;
pub const INPUT_DEV_GEOMETRY: u8 = 0xFF;

struct HubInner {
    active_conn: Option<OwnedFd>,
    geometry_mm: Option<(u32, u32)>,
}

pub struct InputHub {
    socket_path: PathBuf,
    inner: Arc<Mutex<HubInner>>,
    tx: mpsc::UnboundedSender<Vec<u8>>,
    stop_tx: watch::Sender<bool>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl InputHub {
    pub fn start(socket_path: PathBuf, handle: &tokio::runtime::Handle) -> Result<Self, String> {
        let listener = bind_listener(&socket_path)?;
        let inner = Arc::new(Mutex::new(HubInner {
            active_conn: None,
            geometry_mm: None,
        }));
        let (tx, rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (stop_tx, stop_rx) = watch::channel(false);

        let inner_task = Arc::clone(&inner);
        let task = handle.spawn(run_input_hub(listener, inner_task, rx, stop_rx));
        info!("InputHub listening on {}", socket_path.display());

        Ok(Self {
            socket_path,
            inner,
            tx,
            stop_tx,
            task: Mutex::new(Some(task)),
        })
    }

    /// Enqueues a pre-framed packet (`[dev_idx, count, 0, 0, input_event...]`) for Sentry `vinput`.
    pub fn send_packet(&self, packet: Vec<u8>) {
        if packet.len() < 4 {
            return;
        }
        let _ = self.tx.send(packet);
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

    pub fn stop(&self) {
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
    let mut pkt = Vec::with_capacity(12);
    pkt.extend_from_slice(&[INPUT_DEV_GEOMETRY, 0, 0, 0]);
    pkt.extend_from_slice(&width_mm.to_le_bytes());
    pkt.extend_from_slice(&height_mm.to_le_bytes());
    pkt
}

async fn run_input_hub(
    listener: OwnedFd,
    inner: Arc<Mutex<HubInner>>,
    mut rx: mpsc::UnboundedReceiver<Vec<u8>>,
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

    while !*stop_rx.borrow() {
        tokio::select! {
            biased;
            _ = stop_rx.changed() => break,
            ready = async_listener.readable() => {
                let Ok(mut guard) = ready else { break };
                match guard.try_io(|inner_fd| accept_nonblocking(inner_fd.get_ref())) {
                    Ok(Ok(conn)) => {
                        let geom = {
                            let mut st = inner
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            st.active_conn = Some(conn);
                            st.geometry_mm
                        };
                        if let Some((w_mm, h_mm)) = geom {
                            let pkt = encode_geometry_packet(w_mm, h_mm);
                            flush_packet(&inner, &pkt);
                        }
                    }
                    Ok(Err(err)) => {
                        warn!("InputHub accept failed: {err}");
                        break;
                    }
                    Err(_would_block) => {}
                }
            }
            maybe_pkt = rx.recv() => {
                let Some(pkt) = maybe_pkt else { break };
                flush_packet(&inner, &pkt);
            }
        }
    }

    inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .active_conn = None;
}

fn flush_packet(inner: &Mutex<HubInner>, pkt: &[u8]) {
    let mut st = inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(conn) = st.active_conn.as_ref() else {
        return;
    };
    if let Err(err) = send_packet(conn.as_fd(), pkt, &[]) {
        warn!("InputHub send failed, dropping stale client: {err}");
        st.active_conn = None;
    }
}
