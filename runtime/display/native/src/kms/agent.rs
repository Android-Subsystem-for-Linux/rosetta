//! Host bridge to guest `asl-guest-agent` processes over `<socketDir>/s/agent` (`AF_UNIX` +
//! `SOCK_STREAM`), exchanging 4-byte little-endian length-prefixed `asl.display` protobuf
//! frames for native Android IME, bidirectional clipboard, idle-inhibit wakelock, and manual OSK
//! toggle. Supports multiple concurrent guest connections (e.g. primary clipboard/XIM agent alongside
//! KWin's `--kwin-im` or IBus's `--ibus` subprocess).

use std::collections::{HashMap, HashSet};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use log::{info, warn};
use prost::Message;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::util::MutexUnpoisonExt;
pub use asl_abi_agent::{FrameReader, FrameWriter, WriteStep, encode_frame, pb};
use asl_media::async_seqpacket::SocketTask;

use super::KmsEvents;

const CLIPBOARD_FLUSH_TIMEOUT: Duration = Duration::from_millis(500);

struct OutboundFrame {
    bytes: Vec<u8>,
    flushed: Option<oneshot::Sender<()>>,
}

/// Tracks which connected agent clients currently hold a boolean state and reports empty/non-empty
/// edge transitions.
#[derive(Default)]
struct PresenceSet(HashSet<u64>);

impl PresenceSet {
    fn set(&mut self, client_id: u64, active: bool) -> Option<bool> {
        let prev = !self.0.is_empty();
        if active {
            self.0.insert(client_id);
        } else {
            self.0.remove(&client_id);
        }
        let next = !self.0.is_empty();
        (prev != next).then_some(next)
    }

    fn remove_cleared(&mut self, client_id: u64) -> bool {
        let had = !self.0.is_empty();
        self.0.remove(&client_id);
        had && self.0.is_empty()
    }
}

#[derive(Default)]
struct AgentState {
    clients: HashMap<u64, mpsc::UnboundedSender<OutboundFrame>>,
    ime_owner: Option<u64>,
    inhibit_clients: PresenceSet,
    output_mgr_clients: PresenceSet,
    ime_insets_clients: PresenceSet,
    last_display_config: Option<pb::DisplayConfig>,
    last_ime_occlusion: f32,
}

impl AgentState {
    fn broadcast_frame(&mut self, frame: &[u8]) {
        self.clients.retain(|_, tx| {
            tx.send(OutboundFrame {
                bytes: frame.to_vec(),
                flushed: None,
            })
            .is_ok()
        });
    }
}

pub type OutputManagerCallback = Arc<dyn Fn(bool) + Send + Sync>;

pub struct AgentBridge {
    state: Arc<Mutex<AgentState>>,
    task: SocketTask,
}

impl AgentBridge {
    pub fn start(
        socket_path: PathBuf,
        events: Arc<dyn KmsEvents>,
        on_output_manager: OutputManagerCallback,
        handle: &tokio::runtime::Handle,
    ) -> Result<Self, String> {
        if let Some(parent) = socket_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create agent socket dir {}: {e}", parent.display()))?;
        }
        let _ = std::fs::remove_file(&socket_path);
        let listener = {
            let _guard = handle.enter();
            UnixListener::bind(&socket_path)
                .map_err(|e| format!("bind agent socket {}: {e}", socket_path.display()))?
        };
        // Allow non-root guest desktop users inside the container to connect via bind-mounted `/mnt/asl/run/display/agent`.
        let _ = std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o666));

        let state = Arc::new(Mutex::new(AgentState::default()));
        let state_task = Arc::clone(&state);
        info!("AgentBridge listening on {}", socket_path.display());
        let task = SocketTask::spawn("AgentBridge", socket_path, handle, |stop_rx| {
            run_agent_listener(listener, state_task, events, on_output_manager, stop_rx)
        });

        Ok(Self { state, task })
    }

    pub async fn set_clipboard(&self, mime_type: String, data: Vec<u8>) {
        let frame = encode_frame(&pb::HostToGuest {
            payload: Some(pb::host_to_guest::Payload::ClipboardSet(
                pb::ClipboardPayload { mime_type, data },
            )),
        });
        let mut waiters = Vec::new();
        {
            let mut guard = self.state.lock_unpoison();
            guard.clients.retain(|_, tx| {
                let (done_tx, done_rx) = oneshot::channel();
                let ok = tx
                    .send(OutboundFrame {
                        bytes: frame.clone(),
                        flushed: Some(done_tx),
                    })
                    .is_ok();
                if ok {
                    waiters.push(done_rx);
                }
                ok
            });
        }
        let _ = tokio::time::timeout(CLIPBOARD_FLUSH_TIMEOUT, async move {
            for rx in waiters {
                let _ = rx.await;
            }
        })
        .await;
    }

    pub fn send_ime_commit(
        &self,
        preedit_text: String,
        commit_text: String,
        clear_preedit: bool,
        delete_before: i32,
        delete_after: i32,
    ) {
        let frame = encode_frame(&pb::HostToGuest {
            payload: Some(pb::host_to_guest::Payload::ImeUpdate(pb::ImeUpdate {
                preedit_text,
                commit_text,
                clear_preedit,
                delete_before_utf16: delete_before.max(0) as u32,
                delete_after_utf16: delete_after.max(0) as u32,
            })),
        });
        self.state.lock_unpoison().broadcast_frame(&frame);
    }

    pub fn set_display_config(&self, width: u32, height: u32, refresh_mhz: u32, scale: f32) {
        let cfg = pb::DisplayConfig {
            width: width.max(1),
            height: height.max(1),
            refresh_mhz: refresh_mhz.max(1_000),
            scale: if scale > 0.0 { scale } else { 1.0 },
        };
        let frame = encode_frame(&pb::HostToGuest {
            payload: Some(pb::host_to_guest::Payload::DisplayConfig(cfg)),
        });
        let mut guard = self.state.lock_unpoison();
        guard.last_display_config = Some(cfg);
        guard.broadcast_frame(&frame);
    }

    pub fn set_ime_occlusion(&self, bottom_fraction: f32) {
        let clamped = if bottom_fraction.is_finite() {
            bottom_fraction.clamp(0.0, 0.95)
        } else {
            0.0
        };
        let frame = encode_frame(&pb::HostToGuest {
            payload: Some(pb::host_to_guest::Payload::ImeOcclusion(pb::ImeOcclusion {
                bottom_fraction: clamped,
            })),
        });
        let mut guard = self.state.lock_unpoison();
        if (guard.last_ime_occlusion - clamped).abs() < 1e-4 {
            return;
        }
        guard.last_ime_occlusion = clamped;
        guard.broadcast_frame(&frame);
    }

    pub async fn shutdown(&self) {
        self.task.shutdown().await;
        self.state.lock_unpoison().clients.clear();
    }

    pub fn stop(&self) {
        self.task.stop();
        self.state.lock_unpoison().clients.clear();
    }
}

impl Drop for AgentBridge {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn run_agent_listener(
    listener: UnixListener,
    state: Arc<Mutex<AgentState>>,
    events: Arc<dyn KmsEvents>,
    on_output_manager: OutputManagerCallback,
    mut stop_rx: watch::Receiver<bool>,
) {
    let next_id = AtomicU64::new(1);
    let mut client_tasks: Vec<JoinHandle<()>> = Vec::new();
    while !*stop_rx.borrow() {
        tokio::select! {
            biased;
            _ = stop_rx.changed() => break,
            res = listener.accept() => {
                match res {
                    Ok((stream, _)) => {
                        client_tasks.retain(|h| !h.is_finished());
                        let client_id = next_id.fetch_add(1, Ordering::Relaxed);
                        let state_c = Arc::clone(&state);
                        let ev_c = Arc::clone(&events);
                        let om_c = Arc::clone(&on_output_manager);
                        let stop_c = stop_rx.clone();
                        client_tasks.push(tokio::spawn(serve_agent(
                            client_id, stream, state_c, ev_c, om_c, stop_c,
                        )));
                    }
                    Err(err) => {
                        warn!("AgentBridge accept failed: {err}");
                        break;
                    }
                }
            }
        }
    }
    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    for mut task in client_tasks {
        if tokio::time::timeout_at(deadline, &mut task).await.is_err() {
            task.abort();
            let _ = task.await;
        }
    }
}

async fn serve_agent(
    client_id: u64,
    stream: UnixStream,
    state: Arc<Mutex<AgentState>>,
    events: Arc<dyn KmsEvents>,
    on_output_manager: OutputManagerCallback,
    mut stop_rx: watch::Receiver<bool>,
) {
    let (tx, mut rx) = mpsc::unbounded_channel::<OutboundFrame>();
    {
        let mut guard = state.lock_unpoison();
        if let Some(cfg) = guard.last_display_config {
            let _ = tx.send(OutboundFrame {
                bytes: encode_frame(&pb::HostToGuest {
                    payload: Some(pb::host_to_guest::Payload::DisplayConfig(cfg)),
                }),
                flushed: None,
            });
        }
        if guard.last_ime_occlusion > 1e-4 {
            let _ = tx.send(OutboundFrame {
                bytes: encode_frame(&pb::HostToGuest {
                    payload: Some(pb::host_to_guest::Payload::ImeOcclusion(pb::ImeOcclusion {
                        bottom_fraction: guard.last_ime_occlusion,
                    })),
                }),
                flushed: None,
            });
        }
        guard.clients.insert(client_id, tx);
    }

    let mut writer: FrameWriter<Option<oneshot::Sender<()>>> = FrameWriter::new();
    let mut reader = FrameReader::new();

    while !*stop_rx.borrow() {
        let want_write = writer.is_busy();
        tokio::select! {
            biased;
            _ = stop_rx.changed() => break,
            next = rx.recv(), if !want_write => {
                match next {
                    Some(frame) => writer.enqueue(frame.bytes, frame.flushed),
                    None => break,
                }
            }
            w = stream.writable(), if want_write => {
                if w.is_err() {
                    break;
                }
                match writer.try_write(&stream) {
                    WriteStep::Pending => {}
                    WriteStep::Finished(flushed) => {
                        if let Some(done) = flushed {
                            let _ = done.send(());
                        }
                    }
                    WriteStep::Closed => break,
                }
            }
            r = stream.readable() => {
                if r.is_err() {
                    break;
                }
                let ok = reader.pump_reads(&stream, "AgentBridge", |frame| {
                    dispatch_guest_frame(client_id, frame, &state, &events, &on_output_manager);
                });
                if !ok {
                    break;
                }
            }
        }
    }

    let (clear_ime, clear_inhibit, clear_output_mgr, clear_ime_insets) = {
        let mut guard = state.lock_unpoison();
        guard.clients.remove(&client_id);
        let clear_ime = if guard.ime_owner == Some(client_id) {
            guard.ime_owner = None;
            true
        } else {
            false
        };
        let clear_inhibit = guard.inhibit_clients.remove_cleared(client_id);
        let clear_output_mgr = guard.output_mgr_clients.remove_cleared(client_id);
        let clear_ime_insets = guard.ime_insets_clients.remove_cleared(client_id);
        (clear_ime, clear_inhibit, clear_output_mgr, clear_ime_insets)
    };
    if clear_ime {
        events.on_ime_state(false, false, 0.0, 0.0, 0.0, 0.0, 0, 0);
    }
    if clear_inhibit {
        events.on_idle_inhibit(false);
    }
    if clear_output_mgr {
        on_output_manager(false);
    }
    if clear_ime_insets {
        events.on_ime_insets_reserved(false);
    }
}

fn dispatch_guest_frame(
    client_id: u64,
    bytes: &[u8],
    state: &Arc<Mutex<AgentState>>,
    events: &Arc<dyn KmsEvents>,
    on_output_manager: &OutputManagerCallback,
) {
    let Ok(msg) = pb::GuestToHost::decode(bytes) else {
        warn!(
            "AgentBridge received malformed protobuf frame ({} bytes)",
            bytes.len()
        );
        return;
    };
    let Some(payload) = msg.payload else {
        return;
    };
    match payload {
        pb::guest_to_host::Payload::ImeState(st) => {
            let forward = {
                let mut guard = state.lock_unpoison();
                if st.active {
                    guard.ime_owner = Some(client_id);
                    true
                } else if guard.ime_owner == Some(client_id) || guard.ime_owner.is_none() {
                    guard.ime_owner = None;
                    true
                } else {
                    false
                }
            };
            if forward {
                let (has_rect, cx, cy, cw, ch) = if st.active
                    && st.has_cursor_rect
                    && st.cursor_x.is_finite()
                    && st.cursor_y.is_finite()
                    && st.cursor_w.is_finite()
                    && st.cursor_h.is_finite()
                {
                    let nx = st.cursor_x.clamp(0.0, 1.0);
                    let ny = st.cursor_y.clamp(0.0, 1.0);
                    let nw = st.cursor_w.clamp(0.0, 1.0 - nx);
                    let nh = st.cursor_h.clamp(0.0, 1.0 - ny);
                    (true, nx, ny, nw, nh)
                } else {
                    (false, 0.0, 0.0, 0.0, 0.0)
                };
                events.on_ime_state(
                    st.active,
                    has_rect,
                    cx,
                    cy,
                    cw,
                    ch,
                    st.content_purpose as i32,
                    st.content_hint as i32,
                );
            }
        }
        pb::guest_to_host::Payload::ClipboardChanged(cb) => {
            events.on_clipboard(cb.mime_type, cb.data);
        }
        pb::guest_to_host::Payload::IdleInhibit(idle) => {
            if let Some(inhibited) = state
                .lock_unpoison()
                .inhibit_clients
                .set(client_id, idle.inhibited)
            {
                events.on_idle_inhibit(inhibited);
            }
        }
        pb::guest_to_host::Payload::ManualImeToggle(toggle) => {
            events.on_manual_ime_toggle(toggle.show);
        }
        pb::guest_to_host::Payload::OutputManagerState(st) => {
            if let Some(active) = state
                .lock_unpoison()
                .output_mgr_clients
                .set(client_id, st.active)
            {
                on_output_manager(active);
            }
        }
        pb::guest_to_host::Payload::ImeInsetsState(st) => {
            if let Some(reserved) = state
                .lock_unpoison()
                .ime_insets_clients
                .set(client_id, st.reserved)
            {
                events.on_ime_insets_reserved(reserved);
            }
        }
    }
}
