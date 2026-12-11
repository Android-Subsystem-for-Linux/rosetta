//! Pure-Rust standard Wayland server built on Smithay (`wayland_frontend`) and Android
//! zero-copy data plane, running inside `DisplayRole` and directly testable on macOS/Linux hosts.

pub mod clipboard;
pub mod color_management;
pub mod color_params;
pub mod commit;
mod cursor;
pub mod dmabuf;
pub mod foreign_toplevel;
pub mod grab;
mod grab_handlers;
pub mod input_decode;
pub mod layout;
pub mod output;
pub mod scene;
pub mod seat;
pub mod seat_ext;
pub mod shell;
mod shell_handlers;
pub mod shm;
pub mod shm_upload;
pub mod ssd;
pub mod ssd_render;
pub mod state;
pub mod surface_state;
pub mod syncobj;
pub mod syncobj_dispatch;
pub mod tearing;
pub mod wm;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_e2e;
#[cfg(test)]
mod tests_m3;
#[cfg(test)]
mod tests_m3_ext;
#[cfg(test)]
mod tests_m3_fifo;
#[cfg(test)]
mod tests_regressions;
#[cfg(test)]
mod tests_release;
#[cfg(test)]
mod tests_shm;
#[cfg(test)]
mod tests_syncobj;
#[cfg(test)]
mod tests_wm;
#[cfg(test)]
mod tests_wm_protocols;
#[cfg(test)]
mod tests_wm_ssd;

use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};

use calloop::channel::{self, Event as ChannelEvent};
use calloop::generic::Generic;
use calloop::{EventLoop, Interest, Mode, PostAction};
use log::{info, warn};
use smithay::wayland::compositor::CompositorClientState;
use wayland_server::Display;
use wayland_server::backend::{ClientData, ClientId, DisconnectReason};

use crate::bridge::{DisplayBackend, FrameResult};
use crate::gpu_registry::GpuRegistry;
use crate::pixel::DmabufFormatSet;
use crate::syncobj_registry::SyncobjRegistry;

pub use output::DisplayConfig;
pub use ssd_render::{TitlebarFontConfig, TitlebarFontSource};

pub trait WaylandEvents: Send + Sync + 'static {
    fn on_ready(&self, ready: bool);
    fn on_active_windows(&self, count: i32);
    fn on_clipboard(&self, mime_type: String, data: Vec<u8>);
    fn on_pointer_lock(&self, locked: bool);
    fn on_ime_state(&self, active: bool, x: i32, y: i32, width: i32, height: i32);
    fn on_idle_inhibit(&self, inhibited: bool) {
        let _ = inhibited;
    }
}

enum UiCommand {
    Configure(DisplayConfig),
    Scale(f32),
    DisplayMetrics {
        refresh_mhz: u32,
        phys_width_mm: u32,
        phys_height_mm: u32,
    },
    Visibility(bool),
    Redraw,
    InputEvents(Vec<u8>),
    SetClipboard {
        mime_type: String,
        data: Vec<u8>,
    },
    ImeCommit {
        preedit_text: String,
        commit_text: String,
        clear_preedit: bool,
        delete_before: i32,
        delete_after: i32,
    },
    Shutdown,
}

pub(super) struct WaylandClientData {
    pub(super) compositor_state: CompositorClientState,
    disconnect_tx: channel::Sender<ClientId>,
}

impl ClientData for WaylandClientData {
    fn initialized(&self, _client_id: ClientId) {}

    fn disconnected(&self, client_id: ClientId, _reason: DisconnectReason) {
        let _ = self.disconnect_tx.send(client_id);
    }
}

/// Pre-created channels allowing `VsyncPresenter` to obtain async senders before `WaylandServer`
/// starts, eliminating circular ownership during startup and shutdown.
pub struct WaylandChannelSenders {
    ui_tx: channel::Sender<UiCommand>,
    frame_tx: channel::Sender<FrameResult>,
}

impl WaylandChannelSenders {
    pub fn frame_result_sender(&self) -> Arc<dyn Fn(FrameResult) + Send + Sync> {
        let tx = self.frame_tx.clone();
        Arc::new(move |res| {
            let _ = tx.send(res);
        })
    }

    pub fn redraw_notifier(&self) -> Arc<dyn Fn() + Send + Sync> {
        let tx = self.ui_tx.clone();
        Arc::new(move || {
            let _ = tx.send(UiCommand::Redraw);
        })
    }
}

pub struct WaylandChannelReceivers {
    ui_rx: channel::Channel<UiCommand>,
    frame_rx: channel::Channel<FrameResult>,
}

pub struct WaylandServer {
    socket_path: PathBuf,
    ui_tx: channel::Sender<UiCommand>,
    frame_tx: channel::Sender<FrameResult>,
    events: Arc<dyn WaylandEvents>,
    thread: Option<JoinHandle<()>>,
}

impl WaylandServer {
    pub fn prepare_channels() -> (WaylandChannelSenders, WaylandChannelReceivers) {
        let (ui_tx, ui_rx) = channel::channel::<UiCommand>();
        let (frame_tx, frame_rx) = channel::channel::<FrameResult>();
        (
            WaylandChannelSenders { ui_tx, frame_tx },
            WaylandChannelReceivers { ui_rx, frame_rx },
        )
    }

    pub fn start(
        socket_path: PathBuf,
        backend: Arc<dyn DisplayBackend>,
        gpu_registry: Arc<GpuRegistry>,
        syncobj_registry: Arc<SyncobjRegistry>,
        events: Arc<dyn WaylandEvents>,
        initial_config: DisplayConfig,
    ) -> Result<Self, String> {
        let (senders, receivers) = Self::prepare_channels();
        Self::start_with_channels(
            socket_path,
            backend,
            gpu_registry,
            syncobj_registry,
            events,
            initial_config,
            DmabufFormatSet::default(),
            TitlebarFontConfig::default(),
            senders,
            receivers,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_with_channels(
        socket_path: PathBuf,
        backend: Arc<dyn DisplayBackend>,
        gpu_registry: Arc<GpuRegistry>,
        syncobj_registry: Arc<SyncobjRegistry>,
        events: Arc<dyn WaylandEvents>,
        initial_config: DisplayConfig,
        dmabuf_formats: DmabufFormatSet,
        titlebar_fonts: TitlebarFontConfig,
        senders: WaylandChannelSenders,
        receivers: WaylandChannelReceivers,
    ) -> Result<Self, String> {
        if let Some(parent) = socket_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create wayland socket dir {}: {e}", parent.display()))?;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o755));
        }
        let _ = std::fs::remove_file(&socket_path);
        let listener = UnixListener::bind(&socket_path)
            .map_err(|e| format!("bind wayland socket {}: {e}", socket_path.display()))?;
        // Counter Android Zygote's `umask 0077` so root/non-root guest processes can connect.
        std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o666))
            .map_err(|e| format!("chmod wayland socket {}: {e}", socket_path.display()))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("set_nonblocking wayland socket: {e}"))?;

        let WaylandChannelSenders { ui_tx, frame_tx } = senders;
        let WaylandChannelReceivers { ui_rx, frame_rx } = receivers;
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);

        let thread_events = Arc::clone(&events);
        let sock_display = socket_path.display().to_string();
        let thread = thread::Builder::new()
            .name("rosetta-wayland".into())
            .spawn(move || {
                wayland_thread_main(
                    listener,
                    backend,
                    gpu_registry,
                    syncobj_registry,
                    thread_events,
                    initial_config,
                    dmabuf_formats,
                    titlebar_fonts,
                    ui_rx,
                    frame_rx,
                    &ready_tx,
                );
            })
            .map_err(|e| format!("spawn wayland thread: {e}"))?;

        ready_rx
            .recv()
            .map_err(|_| "wayland thread exited during initialization".to_string())??;

        info!("WaylandServer listening on {sock_display}");
        events.on_ready(true);

        Ok(Self {
            socket_path,
            ui_tx,
            frame_tx,
            events,
            thread: Some(thread),
        })
    }

    pub fn frame_result_sender(&self) -> Arc<dyn Fn(FrameResult) + Send + Sync> {
        let tx = self.frame_tx.clone();
        Arc::new(move |res| {
            let _ = tx.send(res);
        })
    }

    pub fn redraw_notifier(&self) -> Arc<dyn Fn() + Send + Sync> {
        let tx = self.ui_tx.clone();
        Arc::new(move || {
            let _ = tx.send(UiCommand::Redraw);
        })
    }

    pub fn update_configure(&self, config: DisplayConfig) {
        let _ = self.ui_tx.send(UiCommand::Configure(config));
    }

    pub fn update_scale(&self, scale: f32) {
        let _ = self.ui_tx.send(UiCommand::Scale(scale));
    }

    pub fn update_display_metrics(
        &self,
        refresh_mhz: u32,
        phys_width_mm: u32,
        phys_height_mm: u32,
    ) {
        let _ = self.ui_tx.send(UiCommand::DisplayMetrics {
            refresh_mhz,
            phys_width_mm,
            phys_height_mm,
        });
    }

    pub fn set_visibility(&self, visible: bool) {
        let _ = self.ui_tx.send(UiCommand::Visibility(visible));
    }

    pub fn send_input_events(&self, events: Vec<u8>) {
        if !events.is_empty() {
            let _ = self.ui_tx.send(UiCommand::InputEvents(events));
        }
    }

    pub fn set_clipboard(&self, mime_type: String, data: Vec<u8>) {
        let _ = self.ui_tx.send(UiCommand::SetClipboard { mime_type, data });
    }

    pub fn send_ime_commit(
        &self,
        preedit_text: String,
        commit_text: String,
        clear_preedit: bool,
        delete_before: i32,
        delete_after: i32,
    ) {
        let _ = self.ui_tx.send(UiCommand::ImeCommit {
            preedit_text,
            commit_text,
            clear_preedit,
            delete_before,
            delete_after,
        });
    }

    pub fn stop(&mut self) {
        let Some(handle) = self.thread.take() else {
            return;
        };
        let _ = self.ui_tx.send(UiCommand::Shutdown);
        let _ = handle.join();
        let _ = std::fs::remove_file(&self.socket_path);
        self.events.on_ready(false);
    }
}

impl Drop for WaylandServer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[allow(clippy::too_many_arguments)]
fn wayland_thread_main(
    listener: UnixListener,
    backend: Arc<dyn DisplayBackend>,
    gpu_registry: Arc<GpuRegistry>,
    syncobj_registry: Arc<SyncobjRegistry>,
    events: Arc<dyn WaylandEvents>,
    initial_config: DisplayConfig,
    dmabuf_formats: DmabufFormatSet,
    titlebar_fonts: TitlebarFontConfig,
    ui_rx: channel::Channel<UiCommand>,
    frame_rx: channel::Channel<FrameResult>,
    ready_tx: &mpsc::SyncSender<Result<(), String>>,
) {
    let mut event_loop: EventLoop<'static, state::CompositorState> = match EventLoop::try_new() {
        Ok(el) => el,
        Err(err) => {
            let _ = ready_tx.send(Err(format!("create calloop EventLoop: {err}")));
            return;
        }
    };
    let display: Display<state::CompositorState> = match Display::new() {
        Ok(d) => d,
        Err(err) => {
            let _ = ready_tx.send(Err(format!("create Wayland Display: {err}")));
            return;
        }
    };
    let dh = display.handle();
    let loop_handle = event_loop.handle();
    let loop_signal = event_loop.get_signal();
    let (sync_wake_tx, sync_wake_rx) = channel::channel::<syncobj::SyncWakeMsg>();

    let mut comp_state = match state::CompositorState::new(
        dh,
        loop_handle.clone(),
        backend,
        gpu_registry,
        syncobj_registry,
        sync_wake_tx,
        events,
        initial_config,
        dmabuf_formats,
        titlebar_fonts,
    ) {
        Ok(s) => s,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    let (disconnect_tx, disconnect_rx) = channel::channel::<ClientId>();
    if let Err(err) = register_sources(
        &loop_handle,
        loop_signal,
        listener,
        display,
        ui_rx,
        frame_rx,
        sync_wake_rx,
        disconnect_rx,
        disconnect_tx,
    ) {
        let _ = ready_tx.send(Err(err));
        return;
    }

    if ready_tx.send(Ok(())).is_err() {
        return;
    }

    let _ = event_loop.run(None, &mut comp_state, |st| {
        st.maybe_submit_scene();
        let _ = st.dh.flush_clients();
    });

    comp_state.shutdown_cleanup();
}

fn register_wayland_sockets(
    loop_handle: &calloop::LoopHandle<'static, state::CompositorState>,
    listener: UnixListener,
    display: Display<state::CompositorState>,
    disconnect_tx: channel::Sender<ClientId>,
) -> Result<(), String> {
    let listen_src = Generic::new(listener, Interest::READ, Mode::Level);
    loop_handle
        .insert_source(listen_src, move |_, listener, st| {
            loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let data = Arc::new(WaylandClientData {
                            compositor_state: CompositorClientState::default(),
                            disconnect_tx: disconnect_tx.clone(),
                        });
                        if let Err(err) = st.dh.insert_client(stream, data) {
                            warn!("insert_client failed: {err}");
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(err) => {
                        warn!("wayland accept failed: {err}");
                        break;
                    }
                }
            }
            Ok(PostAction::Continue)
        })
        .map_err(|e| format!("insert listener source: {e}"))?;

    let display_src = Generic::new(display, Interest::READ, Mode::Level);
    loop_handle
        .insert_source(display_src, |_, display, st| {
            // SAFETY: `dispatch_clients` never closes or replaces the display's internal poll fd.
            let res = unsafe { display.get_mut() }.dispatch_clients(st);
            if let Err(err) = res {
                warn!("wayland dispatch_clients error: {err}");
            }
            Ok(PostAction::Continue)
        })
        .map_err(|e| format!("insert display source: {e}"))?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn register_sources(
    loop_handle: &calloop::LoopHandle<'static, state::CompositorState>,
    loop_signal: calloop::LoopSignal,
    listener: UnixListener,
    display: Display<state::CompositorState>,
    ui_rx: channel::Channel<UiCommand>,
    frame_rx: channel::Channel<FrameResult>,
    sync_wake_rx: channel::Channel<syncobj::SyncWakeMsg>,
    disconnect_rx: channel::Channel<ClientId>,
    disconnect_tx: channel::Sender<ClientId>,
) -> Result<(), String> {
    register_wayland_sockets(loop_handle, listener, display, disconnect_tx)?;

    loop_handle
        .insert_source(ui_rx, move |event, _, st| match event {
            ChannelEvent::Msg(cmd) => handle_ui_command(st, cmd, &loop_signal),
            ChannelEvent::Closed => loop_signal.stop(),
        })
        .map_err(|e| format!("insert ui_rx source: {e}"))?;

    loop_handle
        .insert_source(frame_rx, |event, _, st| {
            if let ChannelEvent::Msg(res) = event {
                st.handle_frame_result(res);
            }
        })
        .map_err(|e| format!("insert frame_rx source: {e}"))?;

    loop_handle
        .insert_source(sync_wake_rx, |event, _, st| {
            if let ChannelEvent::Msg(msg) = event {
                syncobj::on_sync_point_materialized(st, msg);
            }
        })
        .map_err(|e| format!("insert sync_wake_rx source: {e}"))?;

    loop_handle
        .insert_source(disconnect_rx, |event, _, st| {
            if let ChannelEvent::Msg(cid) = event {
                st.handle_client_disconnected(&cid);
            }
        })
        .map_err(|e| format!("insert disconnect_rx source: {e}"))?;

    Ok(())
}

fn handle_ui_command(
    st: &mut state::CompositorState,
    cmd: UiCommand,
    loop_signal: &calloop::LoopSignal,
) {
    match cmd {
        UiCommand::Configure(cfg) => st.update_configure(cfg),
        UiCommand::Scale(scale) => st.update_scale(scale),
        UiCommand::DisplayMetrics {
            refresh_mhz,
            phys_width_mm,
            phys_height_mm,
        } => st.update_display_metrics(refresh_mhz, phys_width_mm, phys_height_mm),
        UiCommand::Visibility(vis) => st.set_visible(vis),
        UiCommand::Redraw => {
            st.mark_scene_dirty();
            st.maybe_submit_scene();
        }
        UiCommand::InputEvents(bytes) => seat::handle_input_batch(st, &bytes),
        UiCommand::SetClipboard { mime_type, data } => {
            clipboard::set_host_clipboard(st, &mime_type, data);
        }
        UiCommand::ImeCommit {
            preedit_text,
            commit_text,
            clear_preedit,
            delete_before,
            delete_after,
        } => {
            seat_ext::handle_ime_commit(
                st,
                &preedit_text,
                &commit_text,
                clear_preedit,
                delete_before,
                delete_after,
            );
        }
        UiCommand::Shutdown => loop_signal.stop(),
    }
}
