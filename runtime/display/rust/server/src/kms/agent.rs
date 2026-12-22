//! Host P2P D-Bus bridge (`dev.asl.DisplayAgent1` at `/dev/asl/DisplayAgent`,
//! `AuthMode::Anonymous` over `<socketDir>/s/agent`) connecting guest `asl-guest-agent`
//! processes for native Android IME, bidirectional clipboard, idle-inhibit wakelock,
//! output management, safe area, and manual OSK toggle.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use asl_dbus::{AuthMode, ClientHandler, P2pDbusServer};
use asl_dbus_contracts::agent::{
    DISPLAY_AGENT_OBJECT_PATH, DisplayAgentInterface, DisplayAgentService, DisplayConfig,
    InitialState, SafeArea,
};
use log::info;
use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use zbus::{Connection, object_server::SignalEmitter};

use crate::util::MutexUnpoisonExt;

use super::KmsEvents;

const CLIPBOARD_FLUSH_TIMEOUT: Duration = Duration::from_millis(500);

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

enum AgentSignal {
    ImeUpdate {
        preedit_text: String,
        commit_text: String,
        clear_preedit: bool,
        delete_before: u32,
        delete_after: u32,
    },
    ClipboardSet {
        mime_type: String,
        data: Vec<u8>,
        ack: oneshot::Sender<()>,
    },
    DisplayConfig(DisplayConfig),
    ImeOcclusion(f32),
    SafeArea(SafeArea),
}

#[derive(Default)]
struct AgentState {
    clients: HashMap<u64, mpsc::UnboundedSender<AgentSignal>>,
    ime_owner: Option<u64>,
    inhibit_clients: PresenceSet,
    output_mgr_clients: PresenceSet,
    ime_insets_clients: PresenceSet,
    safe_area_reports: HashMap<u64, bool>,
    last_display_config: Option<DisplayConfig>,
    last_ime_occlusion: f32,
    last_safe_area: SafeArea,
}

impl AgentState {
    fn snapshot_senders(&self) -> Vec<mpsc::UnboundedSender<AgentSignal>> {
        self.clients.values().cloned().collect()
    }

    /// Any desktop agent that reserves the safe area wins; helper agents (IBus engine, KWin input
    /// method) never report and do not count.
    fn safe_area_support(&self) -> Option<bool> {
        let mut reports = self.safe_area_reports.values();
        let first = *reports.next()?;
        Some(first || reports.any(|&supported| supported))
    }
}

pub type OutputManagerCallback = Arc<dyn Fn(bool) + Send + Sync>;

struct AgentHandler {
    next_id: AtomicU64,
    state: Arc<Mutex<AgentState>>,
    events: Arc<dyn KmsEvents>,
    on_output_manager: OutputManagerCallback,
    rt: Handle,
}

struct AgentGuard {
    client_id: u64,
    signal_rx: Option<mpsc::UnboundedReceiver<AgentSignal>>,
    pump_task: Option<JoinHandle<()>>,
}

struct AgentClient {
    client_id: u64,
    state: Arc<Mutex<AgentState>>,
    events: Arc<dyn KmsEvents>,
    on_output_manager: OutputManagerCallback,
}

#[async_trait::async_trait]
impl DisplayAgentService for AgentClient {
    async fn get_initial_state(&self) -> InitialState {
        let guard = self.state.lock_unpoison();
        InitialState {
            display_config: guard.last_display_config,
            ime_occlusion: guard.last_ime_occlusion,
            safe_area: guard.last_safe_area,
        }
    }

    async fn report_ime_state(
        &self,
        active: bool,
        cursor_x: f64,
        cursor_y: f64,
        cursor_w: f64,
        cursor_h: f64,
        content_purpose: u32,
        content_hint: u32,
        has_cursor_rect: bool,
    ) {
        let forward = {
            let mut guard = self.state.lock_unpoison();
            if active {
                guard.ime_owner = Some(self.client_id);
                true
            } else if guard.ime_owner == Some(self.client_id) || guard.ime_owner.is_none() {
                guard.ime_owner = None;
                true
            } else {
                false
            }
        };
        if forward {
            let (cx, cy, cw, ch) = (
                cursor_x as f32,
                cursor_y as f32,
                cursor_w as f32,
                cursor_h as f32,
            );
            let (has_rect, nx, ny, nw, nh) = if active
                && has_cursor_rect
                && cx.is_finite()
                && cy.is_finite()
                && cw.is_finite()
                && ch.is_finite()
            {
                let nx = cx.clamp(0.0, 1.0);
                let ny = cy.clamp(0.0, 1.0);
                let nw = cw.clamp(0.0, 1.0 - nx);
                let nh = ch.clamp(0.0, 1.0 - ny);
                (true, nx, ny, nw, nh)
            } else {
                (false, 0.0, 0.0, 0.0, 0.0)
            };
            self.events.on_ime_state(
                active,
                has_rect,
                nx,
                ny,
                nw,
                nh,
                content_purpose as i32,
                content_hint as i32,
            );
        }
    }

    async fn report_clipboard(&self, mime_type: String, data: Vec<u8>) {
        self.events.on_clipboard(mime_type, data);
    }

    async fn set_idle_inhibit(&self, inhibited: bool) {
        if let Some(next) = self
            .state
            .lock_unpoison()
            .inhibit_clients
            .set(self.client_id, inhibited)
        {
            self.events.on_idle_inhibit(next);
        }
    }

    async fn toggle_manual_ime(&self, show: bool) {
        self.events.on_manual_ime_toggle(show);
    }

    async fn report_output_manager(&self, active: bool) {
        if let Some(next) = self
            .state
            .lock_unpoison()
            .output_mgr_clients
            .set(self.client_id, active)
        {
            (self.on_output_manager)(next);
        }
    }

    async fn report_ime_insets(&self, reserved: bool) {
        if let Some(next) = self
            .state
            .lock_unpoison()
            .ime_insets_clients
            .set(self.client_id, reserved)
        {
            self.events.on_ime_insets_reserved(next);
        }
    }

    async fn report_safe_area_support(&self, supported: bool) {
        let changed = {
            let mut guard = self.state.lock_unpoison();
            let prev = guard.safe_area_support();
            guard.safe_area_reports.insert(self.client_id, supported);
            let next = guard.safe_area_support();
            (prev != next).then_some(next)
        };
        if let Some(next) = changed {
            self.events.on_safe_area_support(next);
        }
    }
}

impl ClientHandler for AgentHandler {
    type Iface = DisplayAgentInterface;
    type Guard = AgentGuard;

    fn on_accept(&self, _stop_rx: watch::Receiver<bool>) -> (Self::Iface, Self::Guard) {
        let client_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (signal_tx, signal_rx) = mpsc::unbounded_channel();
        self.state
            .lock_unpoison()
            .clients
            .insert(client_id, signal_tx);
        let svc = Arc::new(AgentClient {
            client_id,
            state: Arc::clone(&self.state),
            events: Arc::clone(&self.events),
            on_output_manager: Arc::clone(&self.on_output_manager),
        });
        (
            DisplayAgentInterface::new(svc),
            AgentGuard {
                client_id,
                signal_rx: Some(signal_rx),
                pump_task: None,
            },
        )
    }

    fn on_connected(&self, guard: &mut Self::Guard, conn: Connection) {
        if let Some(rx) = guard.signal_rx.take() {
            guard.pump_task = Some(self.rt.spawn(run_agent_signal_pump(conn, rx)));
        }
    }

    fn on_disconnected(&self, mut guard: Self::Guard) {
        if let Some(task) = guard.pump_task.take() {
            task.abort();
        }
        let client_id = guard.client_id;
        let (clear_ime, clear_inhibit, clear_output_mgr, clear_ime_insets, safe_area) = {
            let mut st = self.state.lock_unpoison();
            st.clients.remove(&client_id);
            let prev_safe_area = st.safe_area_support();
            st.safe_area_reports.remove(&client_id);
            let next_safe_area = st.safe_area_support();
            let safe_area = (prev_safe_area != next_safe_area).then_some(next_safe_area);
            let clear_ime = if st.ime_owner == Some(client_id) {
                st.ime_owner = None;
                true
            } else {
                false
            };
            let clear_inhibit = st.inhibit_clients.remove_cleared(client_id);
            let clear_output_mgr = st.output_mgr_clients.remove_cleared(client_id);
            let clear_ime_insets = st.ime_insets_clients.remove_cleared(client_id);
            (
                clear_ime,
                clear_inhibit,
                clear_output_mgr,
                clear_ime_insets,
                safe_area,
            )
        };
        if clear_ime {
            self.events
                .on_ime_state(false, false, 0.0, 0.0, 0.0, 0.0, 0, 0);
        }
        if clear_inhibit {
            self.events.on_idle_inhibit(false);
        }
        if clear_output_mgr {
            (self.on_output_manager)(false);
        }
        if clear_ime_insets {
            self.events.on_ime_insets_reserved(false);
        }
        if let Some(next) = safe_area {
            self.events.on_safe_area_support(next);
        }
    }
}

async fn run_agent_signal_pump(conn: Connection, mut rx: mpsc::UnboundedReceiver<AgentSignal>) {
    let Ok(emitter) = SignalEmitter::new(&conn, DISPLAY_AGENT_OBJECT_PATH) else {
        return;
    };
    while let Some(sig) = rx.recv().await {
        let res = match sig {
            AgentSignal::ImeUpdate {
                preedit_text,
                commit_text,
                clear_preedit,
                delete_before,
                delete_after,
            } => {
                DisplayAgentInterface::ime_update(
                    &emitter,
                    preedit_text,
                    commit_text,
                    clear_preedit,
                    delete_before,
                    delete_after,
                )
                .await
            }
            AgentSignal::ClipboardSet {
                mime_type,
                data,
                ack,
            } => {
                let r = DisplayAgentInterface::clipboard_set(&emitter, mime_type, data).await;
                let _ = ack.send(());
                r
            }
            AgentSignal::DisplayConfig(cfg) => {
                DisplayAgentInterface::display_config(
                    &emitter,
                    cfg.width,
                    cfg.height,
                    cfg.refresh_mhz,
                    f64::from(cfg.scale),
                )
                .await
            }
            AgentSignal::ImeOcclusion(clamped) => {
                DisplayAgentInterface::ime_occlusion(&emitter, f64::from(clamped)).await
            }
            AgentSignal::SafeArea(area) => {
                DisplayAgentInterface::safe_area(
                    &emitter,
                    area.top,
                    area.bottom,
                    area.left,
                    area.right,
                )
                .await
            }
        };
        if res.is_err() {
            break;
        }
    }
}

pub struct AgentBridge {
    state: Arc<Mutex<AgentState>>,
    server: Mutex<Option<P2pDbusServer>>,
}

impl AgentBridge {
    pub fn start(
        socket_path: PathBuf,
        events: Arc<dyn KmsEvents>,
        on_output_manager: OutputManagerCallback,
        handle: &Handle,
    ) -> Result<Self, String> {
        let state = Arc::new(Mutex::new(AgentState::default()));
        let handler = Arc::new(AgentHandler {
            next_id: AtomicU64::new(1),
            state: Arc::clone(&state),
            events,
            on_output_manager,
            rt: handle.clone(),
        });
        let display_path = socket_path.display().to_string();
        let server = P2pDbusServer::start(
            socket_path,
            AuthMode::Anonymous,
            DISPLAY_AGENT_OBJECT_PATH,
            handle,
            handler,
        )
        .map_err(|e| format!("start AgentBridge P2P D-Bus {display_path}: {e}"))?;
        info!("AgentBridge P2P D-Bus listening on {display_path}");
        Ok(Self {
            state,
            server: Mutex::new(Some(server)),
        })
    }

    pub async fn set_clipboard(&self, mime_type: String, data: Vec<u8>) {
        let senders = self.state.lock_unpoison().snapshot_senders();
        let mut acks = Vec::with_capacity(senders.len());
        for tx in senders {
            let (ack_tx, ack_rx) = oneshot::channel();
            if tx
                .send(AgentSignal::ClipboardSet {
                    mime_type: mime_type.clone(),
                    data: data.clone(),
                    ack: ack_tx,
                })
                .is_ok()
            {
                acks.push(ack_rx);
            }
        }
        let _ = tokio::time::timeout(CLIPBOARD_FLUSH_TIMEOUT, async move {
            for ack in acks {
                let _ = ack.await;
            }
        })
        .await;
    }

    pub fn send_ime_commit(
        &self,
        preedit_text: &str,
        commit_text: &str,
        clear_preedit: bool,
        delete_before: i32,
        delete_after: i32,
    ) {
        let senders = self.state.lock_unpoison().snapshot_senders();
        let del_before = delete_before.max(0) as u32;
        let del_after = delete_after.max(0) as u32;
        for tx in senders {
            let _ = tx.send(AgentSignal::ImeUpdate {
                preedit_text: preedit_text.to_string(),
                commit_text: commit_text.to_string(),
                clear_preedit,
                delete_before: del_before,
                delete_after: del_after,
            });
        }
    }

    pub fn set_display_config(&self, width: u32, height: u32, refresh_mhz: u32, scale: f32) {
        let cfg = DisplayConfig {
            width: width.max(1),
            height: height.max(1),
            refresh_mhz: refresh_mhz.max(1_000),
            scale: if scale > 0.0 { scale } else { 1.0 },
        };
        let senders = {
            let mut guard = self.state.lock_unpoison();
            guard.last_display_config = Some(cfg);
            guard.snapshot_senders()
        };
        for tx in senders {
            let _ = tx.send(AgentSignal::DisplayConfig(cfg));
        }
    }

    pub fn set_ime_occlusion(&self, bottom_fraction: f32) {
        let clamped = if bottom_fraction.is_finite() {
            bottom_fraction.clamp(0.0, 0.95)
        } else {
            0.0
        };
        let senders = {
            let mut guard = self.state.lock_unpoison();
            if (guard.last_ime_occlusion - clamped).abs() < 1e-4 {
                return;
            }
            guard.last_ime_occlusion = clamped;
            guard.snapshot_senders()
        };
        for tx in senders {
            let _ = tx.send(AgentSignal::ImeOcclusion(clamped));
        }
    }

    pub fn set_safe_area(&self, top: u32, bottom: u32, left: u32, right: u32) {
        let area = SafeArea {
            top,
            bottom,
            left,
            right,
        };
        let senders = {
            let mut guard = self.state.lock_unpoison();
            if guard.last_safe_area == area {
                return;
            }
            guard.last_safe_area = area;
            guard.snapshot_senders()
        };
        for tx in senders {
            let _ = tx.send(AgentSignal::SafeArea(area));
        }
    }

    pub async fn shutdown(&self) {
        let srv = self.server.lock_unpoison().take();
        if let Some(s) = srv {
            s.shutdown().await;
        }
        self.state.lock_unpoison().clients.clear();
    }

    pub fn stop(&self) {
        let _ = self.server.lock_unpoison().take();
        self.state.lock_unpoison().clients.clear();
    }
}

impl Drop for AgentBridge {
    fn drop(&mut self) {
        self.stop();
    }
}
