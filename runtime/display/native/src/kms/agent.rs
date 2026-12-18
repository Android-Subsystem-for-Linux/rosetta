//! Host bridge to guest `asl-guest-agent` processes over `<socketDir>/s/agent` (`AF_UNIX` +
//! `SOCK_STREAM`), exchanging 4-byte little-endian length-prefixed `asl.display` protobuf
//! frames for native Android IME, bidirectional clipboard, idle-inhibit wakelock, and manual OSK
//! toggle. Supports multiple concurrent guest connections (e.g. primary clipboard/XIM agent alongside
//! KWin's `--kwin-im` or IBus's `--ibus` subprocess).

use std::collections::{HashMap, HashSet};
use std::io;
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

use super::KmsEvents;

pub mod pb {
    include!(concat!(env!("OUT_DIR"), "/asl.display.rs"));
}

const MAX_AGENT_FRAME_BYTES: usize = 16 * 1024 * 1024;
const CLIPBOARD_FLUSH_TIMEOUT: Duration = Duration::from_millis(500);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

struct OutboundFrame {
    bytes: Vec<u8>,
    flushed: Option<oneshot::Sender<()>>,
}

#[derive(Default)]
struct AgentState {
    clients: HashMap<u64, mpsc::UnboundedSender<OutboundFrame>>,
    ime_owner: Option<u64>,
    inhibit_clients: HashSet<u64>,
    output_mgr_clients: HashSet<u64>,
    ime_insets_clients: HashSet<u64>,
    last_display_config: Option<pb::DisplayConfig>,
    last_ime_occlusion: f32,
}

pub type OutputManagerCallback = Arc<dyn Fn(bool) + Send + Sync>;

pub struct AgentBridge {
    socket_path: PathBuf,
    state: Arc<Mutex<AgentState>>,
    stop_tx: watch::Sender<bool>,
    rt_handle: tokio::runtime::Handle,
    task: Mutex<Option<JoinHandle<()>>>,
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
        let (stop_tx, stop_rx) = watch::channel(false);

        let state_task = Arc::clone(&state);
        let task = handle.spawn(run_agent_listener(
            listener,
            state_task,
            events,
            on_output_manager,
            stop_rx,
        ));
        info!("AgentBridge listening on {}", socket_path.display());

        Ok(Self {
            socket_path,
            state,
            stop_tx,
            rt_handle: handle.clone(),
            task: Mutex::new(Some(task)),
        })
    }

    pub async fn set_clipboard(&self, mime_type: String, data: Vec<u8>) {
        let frame = encode_frame(&pb::HostToGuest {
            payload: Some(pb::host_to_guest::Payload::ClipboardSet(
                pb::ClipboardPayload { mime_type, data },
            )),
        });
        let mut waiters = Vec::new();
        {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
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
        let msg = pb::HostToGuest {
            payload: Some(pb::host_to_guest::Payload::ImeUpdate(pb::ImeUpdate {
                preedit_text,
                commit_text,
                clear_preedit,
                delete_before_utf16: delete_before.max(0) as u32,
                delete_after_utf16: delete_after.max(0) as u32,
            })),
        };
        self.broadcast(&msg);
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
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.last_display_config = Some(cfg);
        guard.clients.retain(|_, tx| {
            tx.send(OutboundFrame {
                bytes: frame.clone(),
                flushed: None,
            })
            .is_ok()
        });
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
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if (guard.last_ime_occlusion - clamped).abs() < 1e-4 {
            return;
        }
        guard.last_ime_occlusion = clamped;
        guard.clients.retain(|_, tx| {
            tx.send(OutboundFrame {
                bytes: frame.clone(),
                flushed: None,
            })
            .is_ok()
        });
    }

    fn broadcast(&self, msg: &pb::HostToGuest) {
        let frame = encode_frame(msg);
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clients.retain(|_, tx| {
            tx.send(OutboundFrame {
                bytes: frame.clone(),
                flushed: None,
            })
            .is_ok()
        });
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
            warn!("AgentBridge shutdown timed out; aborting task");
            handle.abort();
            let _ = handle.await;
        }
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clients
            .clear();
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
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clients
            .clear();
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

impl Drop for AgentBridge {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn encode_frame<M: Message>(msg: &M) -> Vec<u8> {
    let body_len = msg.encoded_len();
    let mut buf = Vec::with_capacity(4 + body_len);
    buf.extend_from_slice(&(body_len as u32).to_le_bytes());
    msg.encode(&mut buf).expect("encoding to Vec cannot fail");
    buf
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
        let mut guard = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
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

    let mut pending_write: Option<(OutboundFrame, usize)> = None;
    let mut read_len = [0u8; 4];
    let mut read_len_off = 0usize;
    let mut read_body: Option<(Vec<u8>, usize)> = None;

    while !*stop_rx.borrow() {
        let want_write = pending_write.is_some();
        tokio::select! {
            biased;
            _ = stop_rx.changed() => break,
            next = rx.recv(), if !want_write => {
                match next {
                    Some(frame) => pending_write = Some((frame, 0)),
                    None => break,
                }
            }
            w = stream.writable(), if want_write => {
                if w.is_err() {
                    break;
                }
                if let Some((frame, off)) = pending_write.as_mut() {
                    match stream.try_write(&frame.bytes[*off..]) {
                        Ok(0) => break,
                        Ok(n) => {
                            *off += n;
                            if *off >= frame.bytes.len() {
                                if let Some(done) = frame.flushed.take() {
                                    let _ = done.send(());
                                }
                                pending_write = None;
                            }
                        }
                        Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {}
                        Err(_) => break,
                    }
                }
            }
            r = stream.readable() => {
                if r.is_err() {
                    break;
                }
                if !pump_reads(
                    client_id,
                    &stream,
                    &mut read_len,
                    &mut read_len_off,
                    &mut read_body,
                    &state,
                    &events,
                    &on_output_manager,
                ) {
                    break;
                }
            }
        }
    }

    let (clear_ime, clear_inhibit, clear_output_mgr, clear_ime_insets) = {
        let mut guard = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clients.remove(&client_id);
        let clear_ime = if guard.ime_owner == Some(client_id) {
            guard.ime_owner = None;
            true
        } else {
            false
        };
        let had_inhibit = !guard.inhibit_clients.is_empty();
        guard.inhibit_clients.remove(&client_id);
        let clear_inhibit = had_inhibit && guard.inhibit_clients.is_empty();
        let had_om = !guard.output_mgr_clients.is_empty();
        guard.output_mgr_clients.remove(&client_id);
        let clear_output_mgr = had_om && guard.output_mgr_clients.is_empty();
        let had_insets = !guard.ime_insets_clients.is_empty();
        guard.ime_insets_clients.remove(&client_id);
        let clear_ime_insets = had_insets && guard.ime_insets_clients.is_empty();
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

#[allow(clippy::too_many_arguments)]
fn pump_reads(
    client_id: u64,
    stream: &UnixStream,
    read_len: &mut [u8; 4],
    read_len_off: &mut usize,
    read_body: &mut Option<(Vec<u8>, usize)>,
    state: &Arc<Mutex<AgentState>>,
    events: &Arc<dyn KmsEvents>,
    on_output_manager: &OutputManagerCallback,
) -> bool {
    loop {
        if let Some((buf, off)) = read_body.as_mut() {
            match stream.try_read(&mut buf[*off..]) {
                Ok(0) => return false,
                Ok(n) => {
                    *off += n;
                    if *off >= buf.len() {
                        let (frame, _) = read_body.take().expect("checked Some");
                        dispatch_guest_frame(client_id, &frame, state, events, on_output_manager);
                    }
                }
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => return true,
                Err(_) => return false,
            }
        } else {
            match stream.try_read(&mut read_len[*read_len_off..]) {
                Ok(0) => return false,
                Ok(n) => {
                    *read_len_off += n;
                    if *read_len_off >= 4 {
                        *read_len_off = 0;
                        let body_len = u32::from_le_bytes(*read_len) as usize;
                        if body_len > MAX_AGENT_FRAME_BYTES {
                            warn!("AgentBridge rejecting oversized frame ({body_len} bytes)");
                            return false;
                        }
                        if body_len == 0 {
                            continue;
                        }
                        *read_body = Some((vec![0u8; body_len], 0));
                    }
                }
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => return true,
                Err(_) => return false,
            }
        }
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
                let mut guard = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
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
            let changed_to = {
                let mut guard = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let prev = !guard.inhibit_clients.is_empty();
                if idle.inhibited {
                    guard.inhibit_clients.insert(client_id);
                } else {
                    guard.inhibit_clients.remove(&client_id);
                }
                let next = !guard.inhibit_clients.is_empty();
                (prev != next).then_some(next)
            };
            if let Some(inhibited) = changed_to {
                events.on_idle_inhibit(inhibited);
            }
        }
        pb::guest_to_host::Payload::ManualImeToggle(toggle) => {
            events.on_manual_ime_toggle(toggle.show);
        }
        pb::guest_to_host::Payload::OutputManagerState(st) => {
            let changed_to = {
                let mut guard = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let prev = !guard.output_mgr_clients.is_empty();
                if st.active {
                    guard.output_mgr_clients.insert(client_id);
                } else {
                    guard.output_mgr_clients.remove(&client_id);
                }
                let next = !guard.output_mgr_clients.is_empty();
                (prev != next).then_some(next)
            };
            if let Some(active) = changed_to {
                on_output_manager(active);
            }
        }
        pb::guest_to_host::Payload::ImeInsetsState(st) => {
            let changed_to = {
                let mut guard = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let prev = !guard.ime_insets_clients.is_empty();
                if st.reserved {
                    guard.ime_insets_clients.insert(client_id);
                } else {
                    guard.ime_insets_clients.remove(&client_id);
                }
                let next = !guard.ime_insets_clients.is_empty();
                (prev != next).then_some(next)
            };
            if let Some(reserved) = changed_to {
                events.on_ime_insets_reserved(reserved);
            }
        }
    }
}
