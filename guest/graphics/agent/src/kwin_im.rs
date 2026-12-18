//! KWin Wayland virtual keyboard backend (`--kwin-im`, launched via `asl-ime.desktop` with
//! KWin's private `WAYLAND_SOCKET` FD) speaking `zwp_input_method_v1` and relaying IME focus,
//! cursor screen coordinates (via a 1x1 zero-input `zwp_input_panel_v1` overlay probe + KWin 6
//! script), preedit, commit, and surrounding-text deletion directly to host `AgentBridge`.

use std::path::PathBuf;

use tokio::sync::mpsc;
use wayland_client::backend::WaylandError;
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_region, wl_registry, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols::wp::input_method::zv1::client::{
    zwp_input_method_context_v1::{self, ZwpInputMethodContextV1},
    zwp_input_method_v1::{self, ZwpInputMethodV1},
    zwp_input_panel_surface_v1::ZwpInputPanelSurfaceV1,
    zwp_input_panel_v1::ZwpInputPanelV1,
};

use crate::kwin_cursor::run_kwin_cursor_tracker;
use crate::proto::{
    CursorRect, ReportedImeKey, WakeReceiver, make_ime_state, pb, poll_fd_with_wake,
    run_host_client_loop, utf16_delete_to_utf8_bytes, wake_channel,
};
use crate::wl_shm_buf::{create_transparent_1x1_buffer, set_empty_input_region};

enum KwinEvent {
    Host(pb::host_to_guest::Payload),
    Cursor(CursorRect),
}

fn spawn_kwin_bridge_thread(
    socket_path: &str,
) -> Result<
    (
        mpsc::UnboundedSender<pb::GuestToHost>,
        WakeReceiver<KwinEvent>,
    ),
    String,
> {
    let path = PathBuf::from(socket_path);
    let (out_tx, out_rx) = mpsc::unbounded_channel();
    let (wake_tx, wake_rx) = wake_channel()?;
    std::thread::Builder::new()
        .name("asl-kwin-link".into())
        .spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            rt.block_on(async move {
                let (in_tx, mut in_rx) = mpsc::unbounded_channel();
                let (cursor_tx, mut cursor_rx) = mpsc::unbounded_channel();
                tokio::spawn(run_host_client_loop(path, out_rx, in_tx));
                tokio::spawn(run_kwin_cursor_tracker(cursor_tx));
                loop {
                    tokio::select! {
                        host_msg = in_rx.recv() => match host_msg {
                            Some(payload) => {
                                if !wake_tx.send(KwinEvent::Host(payload)) {
                                    break;
                                }
                            }
                            None => break,
                        },
                        Some(rect) = cursor_rx.recv() => {
                            if !wake_tx.send(KwinEvent::Cursor(rect)) {
                                break;
                            }
                        }
                    }
                }
            });
        })
        .map_err(|e| format!("spawn kwin bridge thread: {e}"))?;
    Ok((out_tx, wake_rx))
}

pub fn run_kwin_im(socket_path: &str) -> Result<(), String> {
    let conn =
        Connection::connect_to_env().map_err(|e| format!("connect KWin WAYLAND_SOCKET: {e}"))?;
    let mut queue: EventQueue<KwinState> = conn.new_event_queue();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());

    let (host_tx, mut events_rx) = spawn_kwin_bridge_thread(socket_path)?;
    let mut state = KwinState::new(host_tx);

    queue
        .roundtrip(&mut state)
        .map_err(|e| format!("kwin_im roundtrip: {e}"))?;

    loop {
        loop {
            match events_rx.try_recv() {
                Ok(KwinEvent::Host(pb::host_to_guest::Payload::ImeUpdate(upd))) => {
                    state.apply_ime_update(&upd);
                }
                Ok(KwinEvent::Host(
                    pb::host_to_guest::Payload::ClipboardSet(_)
                    | pb::host_to_guest::Payload::DisplayConfig(_)
                    | pb::host_to_guest::Payload::ImeOcclusion(_),
                )) => {}
                Ok(KwinEvent::Cursor(rect)) => state.update_cursor(rect),
                Err(mpsc::error::TryRecvError::Empty) => break,
                Err(mpsc::error::TryRecvError::Disconnected) => return Ok(()),
            }
        }
        let _ = conn.flush();

        if let Some(read_guard) = queue.prepare_read() {
            let ready = poll_fd_with_wake(read_guard.connection_fd(), &events_rx)
                .map_err(|err| format!("kwin_im poll: {err}"))?;
            if ready.primary {
                match read_guard.read() {
                    Ok(_) => {}
                    Err(WaylandError::Io(ref err))
                        if err.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(err) => return Err(format!("kwin_im wayland read: {err}")),
                }
            } else {
                drop(read_guard);
            }
        }
        queue
            .dispatch_pending(&mut state)
            .map_err(|e| format!("kwin_im dispatch: {e}"))?;
    }
}

struct OverlayProbe {
    surface: wl_surface::WlSurface,
    panel_surface: ZwpInputPanelSurfaceV1,
    mapped: bool,
}

struct KwinState {
    host_tx: mpsc::UnboundedSender<pb::GuestToHost>,
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    im: Option<ZwpInputMethodV1>,
    input_panel: Option<ZwpInputPanelV1>,
    transparent_buf: Option<wl_buffer::WlBuffer>,
    overlay: Option<OverlayProbe>,
    ctx: Option<ZwpInputMethodContextV1>,
    serial: u32,
    surrounding: String,
    cursor_byte: usize,
    content_hint: u32,
    content_purpose: u32,
    cursor: Option<CursorRect>,
    reported: Option<ReportedImeKey>,
}

impl KwinState {
    fn new(host_tx: mpsc::UnboundedSender<pb::GuestToHost>) -> Self {
        Self {
            host_tx,
            compositor: None,
            shm: None,
            im: None,
            input_panel: None,
            transparent_buf: None,
            overlay: None,
            ctx: None,
            serial: 0,
            surrounding: String::new(),
            cursor_byte: 0,
            content_hint: 0,
            content_purpose: 0,
            cursor: None,
            reported: None,
        }
    }

    fn map_overlay_probe(&mut self, qh: &QueueHandle<Self>) {
        if self.overlay.is_none() {
            let (Some(comp), Some(panel)) = (self.compositor.as_ref(), self.input_panel.as_ref())
            else {
                return;
            };
            let surface = comp.create_surface(qh, ());
            set_empty_input_region(comp, &surface, qh);
            let panel_surface = panel.get_input_panel_surface(&surface, qh, ());
            panel_surface.set_overlay_panel();
            self.overlay = Some(OverlayProbe {
                surface,
                panel_surface,
                mapped: false,
            });
        }
        if self.transparent_buf.is_none()
            && let Some(shm) = self.shm.as_ref()
        {
            self.transparent_buf = create_transparent_1x1_buffer(shm, qh);
        }
        if let (Some(overlay), Some(buf)) = (self.overlay.as_mut(), self.transparent_buf.as_ref())
            && !overlay.mapped
        {
            overlay.panel_surface.set_overlay_panel();
            overlay.surface.attach(Some(buf), 0, 0);
            overlay.surface.commit();
            overlay.mapped = true;
        }
    }

    fn unmap_overlay_probe(&mut self) {
        if let Some(overlay) = self.overlay.as_mut()
            && overlay.mapped
        {
            overlay.surface.attach(None, 0, 0);
            overlay.surface.commit();
            overlay.mapped = false;
        }
    }

    fn update_cursor(&mut self, rect: CursorRect) {
        if self.ctx.is_none() {
            return;
        }
        self.cursor = Some(rect);
        self.report_ime_state_if_changed();
    }

    fn report_ime_state_if_changed(&mut self) {
        let active = self.ctx.is_some();
        let cursor = if active { self.cursor } else { None };
        let next = ReportedImeKey::new(active, cursor, self.content_purpose, self.content_hint);
        if self.reported == Some(next) {
            return;
        }
        self.reported = Some(next);
        let _ = self.host_tx.send(make_ime_state(
            active,
            cursor,
            self.content_purpose,
            self.content_hint,
        ));
    }

    fn apply_ime_update(&mut self, upd: &pb::ImeUpdate) {
        let Some(ctx) = self.ctx.as_ref() else {
            return;
        };
        if upd.delete_before_utf16 > 0 || upd.delete_after_utf16 > 0 {
            let (before, after) = utf16_delete_to_utf8_bytes(
                &self.surrounding,
                self.cursor_byte,
                upd.delete_before_utf16,
                upd.delete_after_utf16,
            );
            let total = before.saturating_add(after);
            if total > 0 {
                ctx.delete_surrounding_text(-(before as i32), total);
            }
        }
        if !upd.preedit_text.is_empty() {
            ctx.preedit_cursor(upd.preedit_text.len() as i32);
            ctx.preedit_string(
                self.serial,
                upd.preedit_text.clone(),
                upd.preedit_text.clone(),
            );
        } else if upd.clear_preedit {
            ctx.preedit_cursor(0);
            ctx.preedit_string(self.serial, String::new(), String::new());
        }
        if !upd.commit_text.is_empty() {
            ctx.commit_string(self.serial, upd.commit_text.clone());
        }
    }
}

wayland_client::delegate_noop!(KwinState: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(KwinState: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(KwinState: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(KwinState: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(KwinState: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(KwinState: ignore wl_region::WlRegion);
wayland_client::delegate_noop!(KwinState: ignore ZwpInputPanelV1);
wayland_client::delegate_noop!(KwinState: ignore ZwpInputPanelSurfaceV1);

impl Dispatch<wl_registry::WlRegistry, ()> for KwinState {
    fn event(
        state: &mut Self,
        reg: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        match interface.as_str() {
            "wl_compositor" if state.compositor.is_none() => {
                state.compositor = Some(reg.bind::<wl_compositor::WlCompositor, _, _>(
                    name,
                    version.min(4),
                    qh,
                    (),
                ));
            }
            "wl_shm" if state.shm.is_none() => {
                state.shm = Some(reg.bind::<wl_shm::WlShm, _, _>(name, 1, qh, ()));
            }
            "zwp_input_method_v1" if state.im.is_none() => {
                state.im = Some(reg.bind::<ZwpInputMethodV1, _, _>(name, 1, qh, ()));
            }
            "zwp_input_panel_v1" if state.input_panel.is_none() => {
                state.input_panel = Some(reg.bind::<ZwpInputPanelV1, _, _>(name, 1, qh, ()));
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpInputMethodV1, ()> for KwinState {
    fn event(
        state: &mut Self,
        _: &ZwpInputMethodV1,
        event: zwp_input_method_v1::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            zwp_input_method_v1::Event::Activate { id } => {
                if let Some(prev) = state.ctx.replace(id) {
                    prev.destroy();
                }
                state.surrounding.clear();
                state.cursor_byte = 0;
                state.content_hint = 0;
                state.content_purpose = 0;
                state.cursor = None;
                state.map_overlay_probe(qh);
                state.report_ime_state_if_changed();
            }
            zwp_input_method_v1::Event::Deactivate { context } => {
                context.destroy();
                state.ctx = None;
                state.cursor = None;
                state.unmap_overlay_probe();
                state.report_ime_state_if_changed();
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(KwinState, ZwpInputMethodV1, [
        zwp_input_method_v1::EVT_ACTIVATE_OPCODE => (ZwpInputMethodContextV1, ()),
    ]);
}

impl Dispatch<ZwpInputMethodContextV1, ()> for KwinState {
    fn event(
        state: &mut Self,
        _: &ZwpInputMethodContextV1,
        event: zwp_input_method_context_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_input_method_context_v1::Event::SurroundingText { text, cursor, .. } => {
                state.surrounding = text;
                state.cursor_byte = cursor as usize;
            }
            zwp_input_method_context_v1::Event::ContentType { hint, purpose } => {
                state.content_hint = hint;
                state.content_purpose = purpose;
                if state.ctx.is_some() {
                    state.report_ime_state_if_changed();
                }
            }
            zwp_input_method_context_v1::Event::CommitState { serial } => {
                state.serial = serial;
            }
            _ => {}
        }
    }
}
