//! Wayland desktop bridge for Phosh (`phoc`/wlroots) and Plasma Mobile (`kwin_wayland`):
//! - `zwp_input_method_manager_v2` -> Android native IME (when advertised, e.g. Phosh/wlroots).
//! - `ext_data_control_manager_v1` (preferred) / `zwlr_data_control_manager_v1` (fallback) ->
//!   bidirectional clipboard sync with host Android `ClipboardManager` (in [`clipboard`]).
//! - `sm.puri.OSK0` D-Bus service -> Phosh OSK toggle button forwards `ManualImeToggle` to host.
//! - `zwlr_layer_shell_v1` exclusive zones -> host safe area (cutout and gesture bands) in
//!   [`safe_zones`].

mod clipboard;
mod cursor_probe;
mod ime_zone;
mod safe_zones;
#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::sync::mpsc;
use wayland_client::protocol::{
    wl_callback, wl_compositor, wl_output, wl_registry, wl_seat, wl_shm,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_manager_v1::ExtDataControlManagerV1;
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;
use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_manager_v1::ZxdgOutputManagerV1;
use wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_manager_v2::ZwpInputMethodManagerV2,
    zwp_input_method_v2::{self, ZwpInputMethodV2},
};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::ZwlrLayerShellV1;
use wayland_protocols_wlr::output_management::v1::client::zwlr_output_manager_v1::ZwlrOutputManagerV1;

use self::clipboard::ClipboardState;
use self::cursor_probe::CursorProbe;
use self::ime_zone::ImeZone;
pub use self::ime_zone::run_phosh_osk0_dbus;
use self::safe_zones::SafeZones;
use crate::proto::{
    GuestMessage, HostEvent, ImeUpdate, ReportedImeKey, WakeReceiver, make_ime_insets_state,
    make_ime_state, utf16_delete_to_utf8_bytes,
};
use crate::vkb::VirtualKeyboard;
use crate::wl_output::OutputManager;
use crate::wl_shm_buf::pump_wayland_queue;

pub fn run_wayland_bridge(
    host_tx: mpsc::UnboundedSender<GuestMessage>,
    mut host_rx: WakeReceiver<HostEvent>,
    xim_focused: Arc<AtomicBool>,
) -> Result<()> {
    let conn = connect_wayland_with_retry()?;
    let display = conn.display();
    let mut queue: EventQueue<WlState> = conn.new_event_queue();
    let qh = queue.handle();
    let _registry = display.get_registry(&qh, ());

    let mut state = WlState::new(host_tx, xim_focused);
    queue
        .roundtrip(&mut state)
        .context("wayland initial roundtrip")?;
    state.bind_seat_protocols(&qh);
    state.report_safe_area_support();
    let _ = conn.flush();

    loop {
        loop {
            match host_rx.try_recv() {
                Ok(msg) => state.handle_host_msg(msg, &qh),
                Err(mpsc::error::TryRecvError::Empty) => break,
                Err(mpsc::error::TryRecvError::Disconnected) => return Ok(()),
            }
        }
        state.dispatch_next_ime(&display, &qh);
        let _ = conn.flush();

        pump_wayland_queue(&mut queue, &mut state, "wl_ime", |wl_fd, st| {
            st.clipboard
                .poll_with_clipboard(wl_fd, &host_rx, &st.host_tx)
                .context("wayland poll failed")
        })?;
    }
}

fn connect_wayland_with_retry() -> Result<Connection> {
    for _ in 0..120 {
        if let Ok(conn) = Connection::connect_to_env() {
            return Ok(conn);
        }
        if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR") {
            let runtime = std::path::PathBuf::from(runtime_dir);
            for name in ["wayland-0", "wayland-1"] {
                let path = runtime.join(name);
                if path.exists()
                    && let Ok(stream) = std::os::unix::net::UnixStream::connect(&path)
                    && let Ok(conn) = Connection::from_socket(stream)
                {
                    return Ok(conn);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    bail!("timed out waiting for compositor Wayland socket")
}

const MAX_IME_COMMIT_RETRIES: u8 = 16;
const MAX_COALESCED_COMMIT_BYTES: usize = 1024;

#[derive(Clone, Copy)]
struct ImeSyncTag;

struct InflightImeCommit {
    update: ImeUpdate,
    sent_serial: u32,
    activation_epoch: u64,
    retries: u8,
}

fn coalesce_pure_commits(mut first: ImeUpdate, queue: &mut VecDeque<ImeUpdate>) -> ImeUpdate {
    if !first.preedit_text.is_empty() {
        return first;
    }
    while let Some(next) = queue.front() {
        if next.delete_before_utf16 != 0
            || next.delete_after_utf16 != 0
            || !next.preedit_text.is_empty()
            || first.commit_text.len() + next.commit_text.len() > MAX_COALESCED_COMMIT_BYTES
        {
            break;
        }
        let Some(next) = queue.pop_front() else {
            break;
        };
        first.commit_text.push_str(&next.commit_text);
        first.clear_preedit |= next.clear_preedit;
    }
    first
}

pub(crate) struct WlState {
    host_tx: mpsc::UnboundedSender<GuestMessage>,
    xim_focused: Arc<AtomicBool>,
    pub(crate) output: OutputManager,
    clipboard: ClipboardState,
    cursor_probe: CursorProbe,
    ime_zone: ImeZone,
    safe_zones: SafeZones,
    seat: Option<wl_seat::WlSeat>,
    im_mgr: Option<ZwpInputMethodManagerV2>,
    im: Option<ZwpInputMethodV2>,
    vkb_mgr: Option<ZwpVirtualKeyboardManagerV1>,
    vkb: Option<VirtualKeyboard>,
    // Double-buffered zwp_input_method_v2 pending & committed state.
    pending_active: bool,
    pending_saw_deactivate: bool,
    active: bool,
    activation_epoch: u64,
    pending_purpose: u32,
    pending_hint: u32,
    reported_ime_state: Option<ReportedImeKey>,
    pending_surrounding: Option<(String, usize)>,
    surrounding: String,
    cursor_byte: usize,
    done_serial: u32,
    pending_ime: VecDeque<ImeUpdate>,
    inflight_ime: Option<InflightImeCommit>,
}

impl WlState {
    fn new(host_tx: mpsc::UnboundedSender<GuestMessage>, xim_focused: Arc<AtomicBool>) -> Self {
        let output = OutputManager::new(host_tx.clone());
        Self {
            host_tx,
            xim_focused,
            output,
            clipboard: ClipboardState::new(),
            cursor_probe: CursorProbe::new(),
            ime_zone: ImeZone::new(),
            safe_zones: SafeZones::new(),
            seat: None,
            im_mgr: None,
            im: None,
            vkb_mgr: None,
            vkb: None,
            pending_active: false,
            pending_saw_deactivate: false,
            active: false,
            activation_epoch: 0,
            pending_purpose: 0,
            pending_hint: 0,
            reported_ime_state: None,
            pending_surrounding: None,
            surrounding: String::new(),
            cursor_byte: 0,
            done_serial: 0,
            pending_ime: VecDeque::new(),
            inflight_ime: None,
        }
    }

    pub(crate) fn sync_cursor_probe(&mut self, qh: &QueueHandle<Self>) {
        let om_size = self.output.logical_size();
        self.cursor_probe
            .sync(self.active, self.im.as_ref(), om_size, qh);
        self.sync_ime_zone(qh);
    }

    /// Reconciles the safe-area zones first so the IME zone only requests what the bottom safe
    /// zone does not already reserve.
    pub(crate) fn sync_ime_zone(&mut self, qh: &QueueHandle<Self>) {
        let om_size = self.output.logical_size();
        self.safe_zones.sync(&self.cursor_probe, om_size, qh);
        if let Some(reserved) = self.ime_zone.sync(
            self.im.is_some(),
            &self.cursor_probe,
            om_size,
            self.safe_zones.bottom_extent(),
            qh,
        ) {
            let _ = self.host_tx.send(make_ime_insets_state(reserved));
        }
    }

    /// Reports once, after the initial registry roundtrip, whether this compositor lets the agent
    /// reserve the host safe area so the host can fall back to shrinking the output.
    fn report_safe_area_support(&self) {
        let supported = self.safe_zones.has_layer_shell()
            && self.cursor_probe.has_compositor()
            && self.cursor_probe.has_viewporter()
            && self.cursor_probe.has_shm();
        let _ = self.host_tx.send(GuestMessage::SafeAreaSupport(supported));
    }

    fn bind_seat_protocols(&mut self, qh: &QueueHandle<Self>) {
        let Some(seat) = self.seat.as_ref() else {
            return;
        };
        let bound_im = if self.im.is_none()
            && let Some(mgr) = self.im_mgr.as_ref()
        {
            self.im = Some(mgr.get_input_method(seat, qh, ()));
            true
        } else {
            false
        };
        if self.vkb.is_none()
            && let Some(mgr) = self.vkb_mgr.as_ref()
        {
            self.vkb = Some(VirtualKeyboard::new(mgr.create_virtual_keyboard(
                seat,
                qh,
                (),
            )));
        }
        self.clipboard.bind_for_seat(seat, qh);
        if bound_im {
            self.sync_ime_zone(qh);
        }
    }

    fn handle_host_msg(&mut self, msg: HostEvent, qh: &QueueHandle<Self>) {
        match msg {
            HostEvent::ImeUpdate(upd) => self.enqueue_ime_update(upd),
            HostEvent::ClipboardSet(cb) => {
                self.clipboard.apply_host_clipboard(cb, qh);
            }
            HostEvent::DisplayConfig(cfg) => {
                self.cursor_probe
                    .set_fallback_display_config(cfg.width, cfg.height, cfg.scale);
                self.safe_zones.set_mode(cfg.width, cfg.height);
                self.output.set_desired(&cfg, qh);
                self.sync_cursor_probe(qh);
            }
            HostEvent::ImeOcclusion(occ) => {
                self.ime_zone.set_occluded_fraction(occ.bottom_fraction);
                self.sync_ime_zone(qh);
            }
            HostEvent::SafeArea(area) => {
                self.safe_zones.set_area(area);
                self.sync_ime_zone(qh);
            }
        }
    }

    fn enqueue_ime_update(&mut self, upd: ImeUpdate) {
        if self.active && self.im.is_some() {
            self.pending_ime.push_back(upd);
        } else if !self.xim_focused.load(Ordering::Acquire)
            && let Some(vkb) = self.vkb.as_mut()
        {
            // Fallback for Wayland surfaces without text-input-v3 (terminals, SDL, games) when
            // the user manually triggers Android's soft keyboard.
            vkb.send_ime_update(&upd);
        }
    }

    fn dispatch_next_ime(
        &mut self,
        display: &wayland_client::protocol::wl_display::WlDisplay,
        qh: &QueueHandle<Self>,
    ) {
        if self.inflight_ime.is_some() || !self.active || self.im.is_none() {
            return;
        }
        let Some(first) = self.pending_ime.pop_front() else {
            return;
        };
        let merged = coalesce_pure_commits(first, &mut self.pending_ime);
        self.send_im_commit(merged, display, qh, 0);
    }

    fn send_im_commit(
        &mut self,
        upd: ImeUpdate,
        display: &wayland_client::protocol::wl_display::WlDisplay,
        qh: &QueueHandle<Self>,
        retries: u8,
    ) {
        let Some(im) = self.im.as_ref() else {
            return;
        };
        if upd.delete_before_utf16 > 0 || upd.delete_after_utf16 > 0 {
            let (before, after) = utf16_delete_to_utf8_bytes(
                &self.surrounding,
                self.cursor_byte,
                upd.delete_before_utf16,
                upd.delete_after_utf16,
            );
            if before > 0 || after > 0 {
                im.delete_surrounding_text(before, after);
            }
        }
        if !upd.preedit_text.is_empty() {
            let end = upd.preedit_text.len() as i32;
            im.set_preedit_string(upd.preedit_text.clone(), end, end);
        } else if upd.clear_preedit {
            im.set_preedit_string(String::new(), 0, 0);
        }
        if !upd.commit_text.is_empty() {
            im.commit_string(upd.commit_text.clone());
        }
        let sent_serial = self.done_serial;
        im.commit(sent_serial);
        // `zwp_input_method_v2.commit(serial)` is silently ignored by the compositor whenever an
        // in-flight `done` event (e.g. from the focused client's `set_surrounding_text` commit)
        // incremented the compositor's serial before our `commit` arrived. Because Wayland
        // preserves FIFO ordering on the client socket, any `im.done` sent before `commit` arrives
        // strictly before this `wl_display.sync` callback; a serial mismatch on callback proves
        // the commit was dropped and lets us replay it with the updated serial.
        let _ = display.sync(qh, ImeSyncTag);
        self.inflight_ime = Some(InflightImeCommit {
            update: upd,
            sent_serial,
            activation_epoch: self.activation_epoch,
            retries,
        });
    }

    fn report_ime_state_if_changed(&mut self) {
        let cursor = if self.active {
            self.cursor_probe.cursor
        } else {
            None
        };
        let next =
            ReportedImeKey::new(self.active, cursor, self.pending_purpose, self.pending_hint);
        if self.reported_ime_state == Some(next) {
            return;
        }
        self.reported_ime_state = Some(next);
        let _ = self.host_tx.send(make_ime_state(
            self.active,
            cursor,
            self.pending_purpose,
            self.pending_hint,
        ));
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for WlState {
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
            "wl_seat" if state.seat.is_none() => {
                state.seat = Some(reg.bind::<wl_seat::WlSeat, _, _>(name, version.min(7), qh, ()));
                state.bind_seat_protocols(qh);
            }
            "zwp_input_method_manager_v2" if state.im_mgr.is_none() => {
                state.im_mgr = Some(reg.bind::<ZwpInputMethodManagerV2, _, _>(name, 1, qh, ()));
                state.bind_seat_protocols(qh);
            }
            "zwp_virtual_keyboard_manager_v1" if state.vkb_mgr.is_none() => {
                state.vkb_mgr =
                    Some(reg.bind::<ZwpVirtualKeyboardManagerV1, _, _>(name, 1, qh, ()));
                state.bind_seat_protocols(qh);
            }
            "ext_data_control_manager_v1" if !state.clipboard.has_ext_mgr() => {
                state
                    .clipboard
                    .set_ext_mgr(reg.bind::<ExtDataControlManagerV1, _, _>(name, 1, qh, ()));
                state.bind_seat_protocols(qh);
            }
            "zwlr_data_control_manager_v1" if !state.clipboard.has_wlr_mgr() => {
                state
                    .clipboard
                    .set_wlr_mgr(reg.bind::<ZwlrDataControlManagerV1, _, _>(
                        name,
                        version.min(2),
                        qh,
                        (),
                    ));
                state.bind_seat_protocols(qh);
            }
            "wl_compositor" if !state.cursor_probe.has_compositor() => {
                let comp =
                    reg.bind::<wl_compositor::WlCompositor, _, _>(name, version.min(4), qh, ());
                state.cursor_probe.set_compositor(comp);
                state.sync_cursor_probe(qh);
            }
            "wl_shm" if !state.cursor_probe.has_shm() => {
                let shm = reg.bind::<wl_shm::WlShm, _, _>(name, 1, qh, ());
                state.cursor_probe.set_shm(shm);
                state.sync_cursor_probe(qh);
            }
            "wp_viewporter" if !state.cursor_probe.has_viewporter() => {
                let vp = reg.bind::<WpViewporter, _, _>(name, 1, qh, ());
                state.cursor_probe.set_viewporter(vp);
                state.sync_cursor_probe(qh);
            }
            "wl_output" if !state.cursor_probe.has_output() => {
                let output = reg.bind::<wl_output::WlOutput, _, _>(name, version.min(4), qh, ());
                state.cursor_probe.set_output(output, qh);
            }
            "zxdg_output_manager_v1" if !state.cursor_probe.has_xdg_output_mgr() => {
                let mgr = reg.bind::<ZxdgOutputManagerV1, _, _>(name, version.min(3), qh, ());
                state.cursor_probe.set_xdg_output_mgr(mgr, qh);
            }
            "zwlr_output_manager_v1" if !state.output.is_bound() => {
                let mgr = reg.bind::<ZwlrOutputManagerV1, _, _>(name, version.min(4), qh, ());
                state.output.bind(mgr);
            }
            "zwlr_layer_shell_v1" if !state.ime_zone.has_layer_shell() => {
                let shell = reg.bind::<ZwlrLayerShellV1, _, _>(name, version.min(4), qh, ());
                state.safe_zones.set_layer_shell(shell.clone());
                state.ime_zone.set_layer_shell(shell);
                state.sync_ime_zone(qh);
            }
            _ => {}
        }
    }
}

wayland_client::delegate_noop!(WlState: ignore wl_seat::WlSeat);
wayland_client::delegate_noop!(WlState: ignore ZwpInputMethodManagerV2);
wayland_client::delegate_noop!(WlState: ignore ZwpVirtualKeyboardManagerV1);
wayland_client::delegate_noop!(WlState: ignore ZwpVirtualKeyboardV1);

impl Dispatch<wl_callback::WlCallback, ImeSyncTag> for WlState {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        _: &ImeSyncTag,
        conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if !matches!(event, wl_callback::Event::Done { .. }) {
            return;
        }
        let Some(inflight) = state.inflight_ime.take() else {
            return;
        };
        let display = conn.display();
        if state.done_serial != inflight.sent_serial {
            if state.active
                && state.activation_epoch == inflight.activation_epoch
                && inflight.retries < MAX_IME_COMMIT_RETRIES
            {
                state.send_im_commit(inflight.update, &display, qh, inflight.retries + 1);
            }
            return;
        }
        state.dispatch_next_ime(&display, qh);
    }
}

impl Dispatch<ZwpInputMethodV2, ()> for WlState {
    fn event(
        state: &mut Self,
        _: &ZwpInputMethodV2,
        event: zwp_input_method_v2::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            zwp_input_method_v2::Event::Activate => {
                state.pending_active = true;
            }
            zwp_input_method_v2::Event::Deactivate => {
                state.pending_active = false;
                state.pending_saw_deactivate = true;
                state.pending_surrounding = Some((String::new(), 0));
            }
            zwp_input_method_v2::Event::SurroundingText { text, cursor, .. } => {
                state.pending_surrounding = Some((text, cursor as usize));
            }
            zwp_input_method_v2::Event::ContentType { hint, purpose } => {
                state.pending_hint = wenum_to_u32(hint);
                state.pending_purpose = wenum_to_u32(purpose);
            }
            zwp_input_method_v2::Event::Done => {
                state.done_serial = state.done_serial.wrapping_add(1);
                let prev_active = state.active;
                let saw_deactivate = std::mem::take(&mut state.pending_saw_deactivate);
                state.active = state.pending_active;
                if !state.active || saw_deactivate {
                    state.activation_epoch = state.activation_epoch.wrapping_add(1);
                    state.pending_ime.clear();
                    state.inflight_ime = None;
                    state.cursor_probe.teardown();
                }
                if !state.active {
                    state.pending_surrounding = None;
                    state.surrounding.clear();
                    state.cursor_byte = 0;
                } else if let Some((text, cursor)) = state.pending_surrounding.take() {
                    state.surrounding = text;
                    state.cursor_byte = cursor;
                }
                if state.active {
                    state.sync_cursor_probe(qh);
                }
                if state.active || prev_active {
                    state.report_ime_state_if_changed();
                }
            }
            zwp_input_method_v2::Event::Unavailable => {
                state.im = None;
                state.activation_epoch = state.activation_epoch.wrapping_add(1);
                state.pending_ime.clear();
                state.inflight_ime = None;
                state.cursor_probe.teardown();
                state.sync_ime_zone(qh);
                if state.active {
                    state.active = false;
                    state.pending_purpose = 0;
                    state.pending_hint = 0;
                    state.report_ime_state_if_changed();
                }
            }
            _ => {}
        }
    }
}

fn wenum_to_u32<T: Into<u32>>(v: WEnum<T>) -> u32 {
    match v {
        WEnum::Value(val) => val.into(),
        WEnum::Unknown(raw) => raw,
    }
}
