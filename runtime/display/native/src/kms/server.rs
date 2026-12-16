//! Host virtual DRM/KMS server (`<socketDir>/kms`, `AF_UNIX` + `SOCK_SEQPACKET`).
//!
//! Accepts Sentry's `/dev/dri/card0` client connection, multiplexes KMS RPCs, display hotplug
//! configuration updates, VSYNC/present-fence callbacks, and async eventfd acquire waits.

use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use log::{info, warn};
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::Sleep;

use crate::bridge::{DisplayBackend, FrameResult};
use crate::pixel::DmabufFormatSet;
use crate::seqpacket::{accept_nonblocking, bind_listener, recv_packet_async, send_packet_async};

use super::fb::PreparedCommit;
use super::fence::wait_eventfds_async;
use super::protocol::*;
use super::state::ServerState;

const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Debug)]
pub struct KmsDisplayConfig {
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: u32,
    pub scale: f32,
    pub phys_width_mm: u32,
    pub phys_height_mm: u32,
}

impl Default for KmsDisplayConfig {
    fn default() -> Self {
        Self {
            width: 1080,
            height: 1920,
            refresh_mhz: 60_000,
            scale: 2.0,
            phys_width_mm: 70,
            phys_height_mm: 150,
        }
    }
}

impl KmsDisplayConfig {
    /// Derives logical EDID/connector millimeter dimensions from pixel size and requested UI scale
    /// so Phosh, Plasma Mobile (KWin), and GNOME Shell automatically pick the matching HiDPI scale.
    pub fn effective_mm(&self) -> (u32, u32) {
        let scale = if self.scale > 0.0 { self.scale } else { 1.0 };
        let dpi = 96.0 * scale;
        let w_mm = ((self.width.max(1) as f32) * 25.4 / dpi).round().max(1.0) as u32;
        let h_mm = ((self.height.max(1) as f32) * 25.4 / dpi).round().max(1.0) as u32;
        (w_mm, h_mm)
    }

    pub fn touch_geometry_mm(&self) -> (u32, u32) {
        if self.phys_width_mm > 0 && self.phys_height_mm > 0 {
            (self.phys_width_mm, self.phys_height_mm)
        } else {
            self.effective_mm()
        }
    }

    pub(super) fn frame_period(&self) -> Duration {
        let hz = (self.refresh_mhz.max(1_000) as u64) / 1_000;
        Duration::from_micros(1_000_000 / hz.max(1))
    }
}

pub trait KmsEvents: Send + Sync + 'static {
    fn on_ready(&self, ready: bool);
    fn on_kms_active(&self, active: bool);
    fn on_surface_presented(&self, presented: bool);
    fn on_clipboard(&self, mime_type: String, data: Vec<u8>);
    #[allow(clippy::too_many_arguments)]
    fn on_ime_state(
        &self,
        active: bool,
        cursor_x: i32,
        cursor_y: i32,
        width: i32,
        height: i32,
        content_purpose: i32,
        content_hint: i32,
    );
    fn on_idle_inhibit(&self, inhibited: bool);
    fn on_manual_ime_toggle(&self, show: bool);
}

pub struct KmsSenders {
    frame_result_tx: mpsc::UnboundedSender<FrameResult>,
    vblank_tx: mpsc::UnboundedSender<u64>,
    redraw_tx: mpsc::UnboundedSender<()>,
}

impl KmsSenders {
    pub fn frame_result_sender(&self) -> Arc<dyn Fn(FrameResult) + Send + Sync> {
        let tx = self.frame_result_tx.clone();
        Arc::new(move |res| {
            let _ = tx.send(res);
        })
    }

    pub fn vblank_notifier(&self) -> Arc<dyn Fn(u64) + Send + Sync> {
        let tx = self.vblank_tx.clone();
        Arc::new(move |ts_ns| {
            let _ = tx.send(ts_ns);
        })
    }

    pub fn redraw_notifier(&self) -> Arc<dyn Fn() + Send + Sync> {
        let tx = self.redraw_tx.clone();
        Arc::new(move || {
            let _ = tx.send(());
        })
    }
}

pub struct KmsReceivers {
    frame_result_rx: mpsc::UnboundedReceiver<FrameResult>,
    vblank_rx: mpsc::UnboundedReceiver<u64>,
    redraw_rx: mpsc::UnboundedReceiver<()>,
}

pub(super) enum ControlMsg {
    Configure {
        config: KmsDisplayConfig,
        attached: bool,
    },
    UpdateScale(f32),
    UpdateMetrics {
        refresh_mhz: u32,
        phys_width_mm: u32,
        phys_height_mm: u32,
    },
    SetAttached(bool),
    SetOutputManagerActive(bool),
}

pub struct KmsServer {
    socket_path: PathBuf,
    control_tx: mpsc::UnboundedSender<ControlMsg>,
    stop_tx: watch::Sender<bool>,
    rt_handle: tokio::runtime::Handle,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl KmsServer {
    pub fn prepare_channels() -> (KmsSenders, KmsReceivers) {
        let (frame_result_tx, frame_result_rx) = mpsc::unbounded_channel();
        let (vblank_tx, vblank_rx) = mpsc::unbounded_channel();
        let (redraw_tx, redraw_rx) = mpsc::unbounded_channel();
        (
            KmsSenders {
                frame_result_tx,
                vblank_tx,
                redraw_tx,
            },
            KmsReceivers {
                frame_result_rx,
                vblank_rx,
                redraw_rx,
            },
        )
    }

    pub fn start(
        socket_path: PathBuf,
        backend: Arc<dyn DisplayBackend>,
        events: Arc<dyn KmsEvents>,
        initial_config: KmsDisplayConfig,
        dmabuf_formats: &DmabufFormatSet,
        receivers: KmsReceivers,
        handle: &tokio::runtime::Handle,
    ) -> Result<Self, String> {
        let listener = bind_listener(&socket_path)?;
        let (control_tx, control_rx) = mpsc::unbounded_channel();
        let (stop_tx, stop_rx) = watch::channel(false);

        let formats = dmabuf_formats.all_unique_formats();
        let state = ServerState::new(backend, events, initial_config, formats);
        let task = handle.spawn(run_kms_server(
            listener, state, control_rx, receivers, stop_rx,
        ));
        info!("KmsServer listening on {}", socket_path.display());

        Ok(Self {
            socket_path,
            control_tx,
            stop_tx,
            rt_handle: handle.clone(),
            task: Mutex::new(Some(task)),
        })
    }

    pub fn update_configure(&self, config: KmsDisplayConfig, attached: bool) {
        let _ = self
            .control_tx
            .send(ControlMsg::Configure { config, attached });
    }

    pub fn update_scale(&self, scale: f32) {
        let _ = self.control_tx.send(ControlMsg::UpdateScale(scale));
    }

    pub fn update_display_metrics(
        &self,
        refresh_mhz: u32,
        phys_width_mm: u32,
        phys_height_mm: u32,
    ) {
        let _ = self.control_tx.send(ControlMsg::UpdateMetrics {
            refresh_mhz,
            phys_width_mm,
            phys_height_mm,
        });
    }

    pub fn set_attached(&self, attached: bool) {
        let _ = self.control_tx.send(ControlMsg::SetAttached(attached));
    }

    pub fn set_output_manager_active(&self, active: bool) {
        let _ = self
            .control_tx
            .send(ControlMsg::SetOutputManagerActive(active));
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
            warn!("KmsServer shutdown timed out; aborting task");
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

impl Drop for KmsServer {
    fn drop(&mut self) {
        self.stop();
    }
}

struct PendingFence {
    task: Option<JoinHandle<()>>,
    commit_gen: u64,
    tx: mpsc::UnboundedSender<(u64, PreparedCommit)>,
}

impl PendingFence {
    fn new(tx: mpsc::UnboundedSender<(u64, PreparedCommit)>) -> Self {
        Self {
            task: None,
            commit_gen: 0,
            tx,
        }
    }

    fn cancel(&mut self) {
        self.commit_gen = self.commit_gen.wrapping_add(1);
        if let Some(prev) = self.task.take() {
            prev.abort();
        }
    }

    async fn cancel_and_join(&mut self) {
        self.commit_gen = self.commit_gen.wrapping_add(1);
        if let Some(prev) = self.task.take() {
            prev.abort();
            let _ = prev.await;
        }
    }

    fn spawn(&mut self, wait_fds: Vec<OwnedFd>, commit: PreparedCommit) {
        self.cancel();
        let commit_gen = self.commit_gen;
        let tx = self.tx.clone();
        self.task = Some(tokio::spawn(async move {
            wait_eventfds_async(wait_fds).await;
            let _ = tx.send((commit_gen, commit));
        }));
    }
}

async fn run_kms_server(
    listener: OwnedFd,
    mut state: ServerState,
    mut control_rx: mpsc::UnboundedReceiver<ControlMsg>,
    mut receivers: KmsReceivers,
    mut stop_rx: watch::Receiver<bool>,
) {
    // SAFETY: `listener` is a valid non-blocking `OwnedFd` exclusively owned by `AsyncFd`.
    let async_listener =
        match unsafe { AsyncFd::register_with_interest(listener, Interest::READABLE) } {
            Ok(fd) => fd,
            Err(err) => {
                warn!("KmsServer AsyncFd(listener) failed: {err}");
                return;
            }
        };

    state.events.on_ready(true);
    state.ready_emitted = true;

    let mut active_conn: Option<AsyncFd<OwnedFd>> = None;
    let mut recv_buf = vec![0u8; KMS_WIRE_MAX_RECV];
    let (ready_commit_tx, mut ready_commit_rx) = mpsc::unbounded_channel::<(u64, PreparedCommit)>();
    let mut pending_fence = PendingFence::new(ready_commit_tx);

    let pace_sleep = tokio::time::sleep(Duration::from_secs(3600));
    tokio::pin!(pace_sleep);
    let mode_match_sleep = tokio::time::sleep(Duration::from_secs(3600));
    tokio::pin!(mode_match_sleep);
    let mut pkt_stop_rx = stop_rx.clone();

    while !*stop_rx.borrow() {
        let has_conn = active_conn.is_some();
        let has_paced = state.has_paced_completion();
        let has_mode_match = state.mode_match_deadline().is_some();

        tokio::select! {
            biased;
            _ = stop_rx.changed() => break,
            Some(msg) = control_rx.recv() => {
                state.handle_control(msg, active_conn.as_ref()).await;
                if let Some(deadline) = state.mode_match_deadline() {
                    mode_match_sleep.as_mut().reset(deadline);
                }
            }
            Some(res) = receivers.frame_result_rx.recv() => {
                state.handle_frame_result(res, active_conn.as_ref(), &mut pace_sleep).await;
            }
            Some(ts_ns) = receivers.vblank_rx.recv() => {
                state.handle_vblank(ts_ns, active_conn.as_ref()).await;
            }
            Some(()) = receivers.redraw_rx.recv() => {
                state.resubmit_for_redraw();
            }
            Some((commit_gen, commit)) = ready_commit_rx.recv() => {
                if commit_gen != pending_fence.commit_gen {
                    continue;
                }
                pending_fence.task = None;
                state.submit_prepared(commit, &mut pace_sleep);
            }
            () = &mut pace_sleep, if has_paced => {
                state.fire_paced_completion(active_conn.as_ref()).await;
            }
            () = &mut mode_match_sleep, if has_mode_match => {
                state.on_mode_match_timeout();
            }
            ready = async_listener.readable() => {
                let Ok(mut guard) = ready else { break };
                match guard.try_io(|inner| accept_nonblocking(inner.get_ref())) {
                    Ok(Ok(conn_fd)) => {
                        pending_fence.cancel_and_join().await;
                        while ready_commit_rx.try_recv().is_ok() {}
                        state.reset_client_state();
                        // SAFETY: `conn_fd` is a valid non-blocking `OwnedFd` exclusively owned by `AsyncFd`.
                        match unsafe {
                            AsyncFd::register_with_interest(
                                conn_fd,
                                Interest::READABLE | Interest::WRITABLE,
                            )
                        } {
                            Ok(afd) => active_conn = Some(afd),
                            Err(err) => {
                                warn!("KmsServer AsyncFd(client) failed: {err}");
                                active_conn = None;
                            }
                        }
                    }
                    Ok(Err(err)) => {
                        warn!("KmsServer accept failed: {err}");
                        break;
                    }
                    Err(_would_block) => {}
                }
            }
            pkt = async {
                let conn = active_conn.as_ref().expect("guarded by has_conn");
                recv_packet_async(conn, &mut pkt_stop_rx, &mut recv_buf).await
            }, if has_conn => {
                let Some((nbytes, fds)) = pkt else {
                    pending_fence.cancel_and_join().await;
                    while ready_commit_rx.try_recv().is_ok() {}
                    active_conn = None;
                    state.reset_client_state();
                    continue;
                };
                handle_rpc_packet(
                    &recv_buf[..nbytes],
                    fds,
                    &mut state,
                    active_conn.as_ref().expect("active"),
                    &mut pending_fence,
                    &mut pace_sleep,
                )
                .await;
            }
        }
    }

    pending_fence.cancel_and_join().await;
    while ready_commit_rx.try_recv().is_ok() {}
    state.reset_client_state();
    if state.ready_emitted {
        state.events.on_ready(false);
    }
}

async fn handle_rpc_packet(
    raw: &[u8],
    fds: Vec<OwnedFd>,
    state: &mut ServerState,
    conn: &AsyncFd<OwnedFd>,
    pending_fence: &mut PendingFence,
    pace_timer: &mut std::pin::Pin<&mut Sleep>,
) {
    let Some((hdr, payload)) = decode_header(raw) else {
        return;
    };
    match hdr.op {
        KMS_OP_GET_DISPLAY_INFO => {
            let body = encode_display_info_payload(&state.display_info());
            let _ =
                send_packet_async(conn, &encode_packet(hdr.op, hdr.req_id, 0, &body), &[]).await;
        }
        KMS_OP_ADD_FB => {
            let errno = match decode_add_fb(payload) {
                Some(req) => state.handle_add_fb(req, fds),
                None => libc::EINVAL as u32,
            };
            let _ =
                send_packet_async(conn, &encode_packet(hdr.op, hdr.req_id, errno, &[]), &[]).await;
        }
        KMS_OP_RM_FB => {
            let errno = match decode_rm_fb(payload) {
                Some(fb_id) => state.handle_rm_fb(fb_id),
                None => libc::EINVAL as u32,
            };
            let _ =
                send_packet_async(conn, &encode_packet(hdr.op, hdr.req_id, errno, &[]), &[]).await;
        }
        KMS_OP_ATOMIC_COMMIT => {
            let Some(req) = decode_atomic_commit(payload) else {
                let _ = send_packet_async(
                    conn,
                    &encode_packet(hdr.op, hdr.req_id, libc::EINVAL as u32, &[]),
                    &[],
                )
                .await;
                return;
            };
            match state.prepare_atomic_commit(req, &fds) {
                Ok((maybe_commit, wait_fds)) => {
                    let _ =
                        send_packet_async(conn, &encode_packet(hdr.op, hdr.req_id, 0, &[]), &[])
                            .await;
                    if let Some(commit) = maybe_commit {
                        if wait_fds.is_empty() {
                            pending_fence.cancel();
                            state.submit_prepared(commit, pace_timer);
                        } else {
                            pending_fence.spawn(wait_fds, commit);
                        }
                    }
                }
                Err(errno) => {
                    let _ = send_packet_async(
                        conn,
                        &encode_packet(hdr.op, hdr.req_id, errno, &[]),
                        &[],
                    )
                    .await;
                }
            }
        }
        KMS_OP_WAIT_VBLANK => {
            let errno = if decode_wait_vblank(payload).is_some() {
                state.pending_vblank_wait = true;
                if state.attached {
                    state.backend.request_vblank();
                } else {
                    state.arm_paced_completion(None, true, pace_timer);
                }
                0
            } else {
                libc::EINVAL as u32
            };
            let _ =
                send_packet_async(conn, &encode_packet(hdr.op, hdr.req_id, errno, &[]), &[]).await;
        }
        KMS_OP_DIRTY_FB => {
            let errno = match decode_dirty_fb(payload) {
                Some(req) => state.handle_dirty_fb(&req),
                None => libc::EINVAL as u32,
            };
            let _ =
                send_packet_async(conn, &encode_packet(hdr.op, hdr.req_id, errno, &[]), &[]).await;
        }
        _ => {
            let _ = send_packet_async(
                conn,
                &encode_packet(hdr.op, hdr.req_id, libc::EINVAL as u32, &[]),
                &[],
            )
            .await;
        }
    }
}
