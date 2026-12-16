//! Wayland desktop bridge for Phosh (`phoc`/wlroots) and Plasma Mobile (`kwin_wayland`):
//! - `zwp_input_method_manager_v2` -> Android native IME (when advertised, e.g. Phosh/wlroots).
//! - `ext_data_control_manager_v1` (preferred) / `zwlr_data_control_manager_v1` (fallback) ->
//!   bidirectional clipboard sync with host Android `ClipboardManager` (in [`clipboard`]).
//! - `sm.puri.OSK0` D-Bus service -> Phosh OSK toggle button forwards `ManualImeToggle` to host.

mod clipboard;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::mpsc;
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_manager_v1::ExtDataControlManagerV1;
use wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_manager_v2::ZwpInputMethodManagerV2,
    zwp_input_method_v2::{self, ZwpInputMethodV2},
};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1;
use wayland_protocols_wlr::output_management::v1::client::zwlr_output_manager_v1::ZwlrOutputManagerV1;

use self::clipboard::ClipboardState;
use crate::proto::{
    WakeReceiver, make_ime_state, make_manual_ime_toggle, pb, utf16_delete_to_utf8_bytes,
};
use crate::vkb::VirtualKeyboard;
use crate::wl_output::OutputManager;

pub fn run_wayland_bridge(
    host_tx: mpsc::UnboundedSender<pb::GuestToHost>,
    mut host_rx: WakeReceiver<pb::host_to_guest::Payload>,
    enable_phosh_osk: bool,
    xim_focused: Arc<AtomicBool>,
) -> Result<(), String> {
    if enable_phosh_osk {
        let tx = host_tx.clone();
        let _ = std::thread::Builder::new()
            .name("asl-phosh-osk0".into())
            .spawn(move || {
                let _ = run_phosh_osk0_dbus(tx);
            });
    }

    let conn = connect_wayland_with_retry()?;
    let mut queue: EventQueue<WlState> = conn.new_event_queue();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());

    let mut state = WlState::new(host_tx, xim_focused);
    queue
        .roundtrip(&mut state)
        .map_err(|e| format!("wayland initial roundtrip: {e}"))?;
    state.bind_seat_protocols(&qh);
    let _ = conn.flush();

    loop {
        loop {
            match host_rx.try_recv() {
                Ok(msg) => state.handle_host_msg(msg, &qh),
                Err(mpsc::error::TryRecvError::Empty) => break,
                Err(mpsc::error::TryRecvError::Disconnected) => return Ok(()),
            }
        }
        let _ = conn.flush();

        if let Some(guard) = queue.prepare_read() {
            let wl_ready = state
                .clipboard
                .poll_with_clipboard(guard.connection_fd(), &host_rx, &state.host_tx)
                .map_err(|err| format!("wayland poll failed: {err}"))?;
            if wl_ready {
                if let Err(err) = guard.read() {
                    return Err(format!("wayland read failed: {err}"));
                }
            } else {
                drop(guard);
            }
        }
        queue
            .dispatch_pending(&mut state)
            .map_err(|e| format!("wayland dispatch failed: {e}"))?;
    }
}

fn connect_wayland_with_retry() -> Result<Connection, String> {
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
    Err("timed out waiting for compositor Wayland socket".into())
}

pub(crate) struct WlState {
    host_tx: mpsc::UnboundedSender<pb::GuestToHost>,
    xim_focused: Arc<AtomicBool>,
    pub(crate) output: OutputManager,
    clipboard: ClipboardState,
    seat: Option<wl_seat::WlSeat>,
    im_mgr: Option<ZwpInputMethodManagerV2>,
    im: Option<ZwpInputMethodV2>,
    vkb_mgr: Option<ZwpVirtualKeyboardManagerV1>,
    vkb: Option<VirtualKeyboard>,
    // Double-buffered zwp_input_method_v2 pending & committed state.
    pending_active: bool,
    active: bool,
    pending_purpose: u32,
    pending_hint: u32,
    pending_surrounding: Option<(String, usize)>,
    surrounding: String,
    cursor_byte: usize,
    done_serial: u32,
}

impl WlState {
    fn new(host_tx: mpsc::UnboundedSender<pb::GuestToHost>, xim_focused: Arc<AtomicBool>) -> Self {
        let output = OutputManager::new(host_tx.clone());
        Self {
            host_tx,
            xim_focused,
            output,
            clipboard: ClipboardState::new(),
            seat: None,
            im_mgr: None,
            im: None,
            vkb_mgr: None,
            vkb: None,
            pending_active: false,
            active: false,
            pending_purpose: 0,
            pending_hint: 0,
            pending_surrounding: None,
            surrounding: String::new(),
            cursor_byte: 0,
            done_serial: 0,
        }
    }

    fn bind_seat_protocols(&mut self, qh: &QueueHandle<Self>) {
        let Some(seat) = self.seat.as_ref() else {
            return;
        };
        if self.im.is_none()
            && let Some(mgr) = self.im_mgr.as_ref()
        {
            self.im = Some(mgr.get_input_method(seat, qh, ()));
        }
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
    }

    fn handle_host_msg(&mut self, msg: pb::host_to_guest::Payload, qh: &QueueHandle<Self>) {
        match msg {
            pb::host_to_guest::Payload::ImeUpdate(upd) => self.apply_ime_update(&upd),
            pb::host_to_guest::Payload::ClipboardSet(cb) => {
                self.clipboard.apply_host_clipboard(cb, qh);
            }
            pb::host_to_guest::Payload::DisplayConfig(cfg) => self.output.set_desired(&cfg, qh),
        }
    }

    fn apply_ime_update(&mut self, upd: &pb::ImeUpdate) {
        if self.active
            && let Some(im) = self.im.as_ref()
        {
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
            im.commit(self.done_serial);
        } else if !self.xim_focused.load(Ordering::Acquire)
            && let Some(vkb) = self.vkb.as_mut()
        {
            // Fallback for Wayland surfaces without text-input-v3 (terminals, SDL, games) when
            // the user manually triggers Android's soft keyboard.
            vkb.send_ime_update(upd);
        }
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
            "zwlr_output_manager_v1" if !state.output.is_bound() => {
                let mgr = reg.bind::<ZwlrOutputManagerV1, _, _>(name, version.min(4), qh, ());
                state.output.bind(mgr);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for WlState {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpInputMethodManagerV2, ()> for WlState {
    fn event(
        _: &mut Self,
        _: &ZwpInputMethodManagerV2,
        _: <ZwpInputMethodManagerV2 as Proxy>::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpVirtualKeyboardManagerV1, ()> for WlState {
    fn event(
        _: &mut Self,
        _: &ZwpVirtualKeyboardManagerV1,
        _: <ZwpVirtualKeyboardManagerV1 as Proxy>::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpVirtualKeyboardV1, ()> for WlState {
    fn event(
        _: &mut Self,
        _: &ZwpVirtualKeyboardV1,
        _: <ZwpVirtualKeyboardV1 as Proxy>::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpInputMethodV2, ()> for WlState {
    fn event(
        state: &mut Self,
        _: &ZwpInputMethodV2,
        event: zwp_input_method_v2::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_input_method_v2::Event::Activate => {
                state.pending_active = true;
            }
            zwp_input_method_v2::Event::Deactivate => {
                state.pending_active = false;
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
                state.active = state.pending_active;
                if !state.active {
                    state.pending_surrounding = None;
                    state.surrounding.clear();
                    state.cursor_byte = 0;
                } else if let Some((text, cursor)) = state.pending_surrounding.take() {
                    state.surrounding = text;
                    state.cursor_byte = cursor;
                }
                if state.active || prev_active {
                    let _ = state.host_tx.send(make_ime_state(
                        state.active,
                        0,
                        0,
                        0,
                        0,
                        state.pending_purpose,
                        state.pending_hint,
                    ));
                }
            }
            zwp_input_method_v2::Event::Unavailable => {
                state.im = None;
                if state.active {
                    state.active = false;
                    let _ = state.host_tx.send(make_ime_state(false, 0, 0, 0, 0, 0, 0));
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

fn run_phosh_osk0_dbus(host_tx: mpsc::UnboundedSender<pb::GuestToHost>) -> Result<(), String> {
    struct PhoshOsk {
        host_tx: mpsc::UnboundedSender<pb::GuestToHost>,
        visible: Arc<AtomicBool>,
    }

    #[zbus::interface(name = "sm.puri.OSK0")]
    impl PhoshOsk {
        #[zbus(property)]
        fn visible(&self) -> bool {
            self.visible.load(Ordering::Relaxed)
        }

        fn set_visible(&self, value: bool) {
            self.visible.store(value, Ordering::Relaxed);
            let _ = self.host_tx.send(make_manual_ime_toggle(value));
        }
    }

    zbus::block_on(async move {
        let _conn = zbus::connection::Builder::session()
            .name("sm.puri.OSK0")
            .serve_at(
                "/sm/puri/OSK0",
                PhoshOsk {
                    host_tx,
                    visible: Arc::new(AtomicBool::new(false)),
                },
            )
            .build()
            .await
            .map_err(|e| format!("connect session bus for sm.puri.OSK0: {e}"))?;
        std::future::pending::<()>().await;
        Ok(())
    })
}
