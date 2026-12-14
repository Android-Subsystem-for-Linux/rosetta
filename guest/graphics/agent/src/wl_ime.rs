//! Wayland desktop bridge for Phosh (`phoc`/wlroots) and Plasma Mobile (`kwin_wayland`):
//! - `zwp_input_method_manager_v2` -> Android native IME (when advertised, e.g. Phosh/wlroots).
//! - `ext_data_control_manager_v1` (preferred) / `zwlr_data_control_manager_v1` (fallback) ->
//!   bidirectional clipboard sync with host Android `ClipboardManager`.
//! - `sm.puri.OSK0` D-Bus service -> Phosh OSK toggle button forwards `ManualImeToggle` to host.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::mpsc;
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
    ext_data_control_source_v1::{self, ExtDataControlSourceV1},
};
use wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_manager_v2::ZwpInputMethodManagerV2,
    zwp_input_method_v2::{self, ZwpInputMethodV2},
};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1::{self, ZwlrDataControlOfferV1},
    zwlr_data_control_source_v1::{self, ZwlrDataControlSourceV1},
};
use wayland_protocols_wlr::output_management::v1::client::zwlr_output_manager_v1::ZwlrOutputManagerV1;

use crate::proto::{
    WakeReceiver, make_clipboard_changed, make_ime_state, make_manual_ime_toggle, pb,
    utf16_delete_to_utf8_bytes,
};
use crate::vkb::VirtualKeyboard;
use crate::wl_output::OutputManager;

const TEXT_MIMES: &[&str] = &["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];
const MAX_CLIPBOARD_BYTES: usize = 4 * 1024 * 1024;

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
            let wl_fd = guard.connection_fd();
            let wake_fd = host_rx.wake_fd();
            let mut pfds = [
                rustix::event::PollFd::new(&wl_fd, rustix::event::PollFlags::IN),
                rustix::event::PollFd::new(&wake_fd, rustix::event::PollFlags::IN),
            ];
            match rustix::event::poll(&mut pfds, None) {
                Ok(_) => {
                    let wake_ready = pfds[1].revents().contains(rustix::event::PollFlags::IN);
                    let wl_ready = !pfds[0].revents().is_empty();
                    if wl_ready {
                        if let Err(err) = guard.read() {
                            return Err(format!("wayland read failed: {err}"));
                        }
                    } else {
                        drop(guard);
                    }
                    if wake_ready {
                        host_rx.drain_wake();
                    }
                }
                Err(rustix::io::Errno::INTR) => drop(guard),
                Err(err) => return Err(format!("wayland poll failed: {err}")),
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
    seat: Option<wl_seat::WlSeat>,
    im_mgr: Option<ZwpInputMethodManagerV2>,
    im: Option<ZwpInputMethodV2>,
    vkb_mgr: Option<ZwpVirtualKeyboardManagerV1>,
    vkb: Option<VirtualKeyboard>,
    ext_dc_mgr: Option<ExtDataControlManagerV1>,
    ext_dc_dev: Option<ExtDataControlDeviceV1>,
    ext_dc_src: Option<ExtDataControlSourceV1>,
    wlr_dc_mgr: Option<ZwlrDataControlManagerV1>,
    wlr_dc_dev: Option<ZwlrDataControlDeviceV1>,
    wlr_dc_src: Option<ZwlrDataControlSourceV1>,
    ext_offers: HashMap<u32, Vec<String>>,
    wlr_offers: HashMap<u32, Vec<String>>,
    our_clipboard: Option<(String, Vec<u8>)>,
    last_host_clip: Vec<u8>,
    // Double-buffered zwp_input_method_v2 pending & committed state.
    pending_active: bool,
    active: bool,
    pending_purpose: u32,
    pending_hint: u32,
    pending_surrounding: String,
    pending_cursor: usize,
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
            seat: None,
            im_mgr: None,
            im: None,
            vkb_mgr: None,
            vkb: None,
            ext_dc_mgr: None,
            ext_dc_dev: None,
            ext_dc_src: None,
            wlr_dc_mgr: None,
            wlr_dc_dev: None,
            wlr_dc_src: None,
            ext_offers: HashMap::new(),
            wlr_offers: HashMap::new(),
            our_clipboard: None,
            last_host_clip: Vec::new(),
            pending_active: false,
            active: false,
            pending_purpose: 0,
            pending_hint: 0,
            pending_surrounding: String::new(),
            pending_cursor: 0,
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
        if self.ext_dc_dev.is_none()
            && let Some(mgr) = self.ext_dc_mgr.as_ref()
        {
            self.ext_dc_dev = Some(mgr.get_data_device(seat, qh, ()));
        } else if self.ext_dc_dev.is_none()
            && self.wlr_dc_dev.is_none()
            && let Some(mgr) = self.wlr_dc_mgr.as_ref()
        {
            self.wlr_dc_dev = Some(mgr.get_data_device(seat, qh, ()));
        }
    }

    fn handle_host_msg(&mut self, msg: pb::host_to_guest::Payload, qh: &QueueHandle<Self>) {
        match msg {
            pb::host_to_guest::Payload::ImeUpdate(upd) => self.apply_ime_update(&upd),
            pb::host_to_guest::Payload::ClipboardSet(cb) => self.apply_host_clipboard(cb, qh),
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

    fn apply_host_clipboard(&mut self, cb: pb::ClipboardSet, qh: &QueueHandle<Self>) {
        if cb.data == self.last_host_clip && self.our_clipboard.is_some() {
            return;
        }
        self.last_host_clip.clone_from(&cb.data);
        let mime = if cb.mime_type.is_empty() {
            "text/plain;charset=utf-8".to_owned()
        } else {
            cb.mime_type
        };
        self.our_clipboard = Some((mime.clone(), cb.data));

        if let (Some(mgr), Some(dev)) = (self.ext_dc_mgr.as_ref(), self.ext_dc_dev.as_ref()) {
            let src = mgr.create_data_source(qh, ());
            src.offer(mime.clone());
            if mime.starts_with("text/plain") {
                for extra in TEXT_MIMES {
                    if *extra != mime {
                        src.offer((*extra).to_owned());
                    }
                }
            }
            dev.set_selection(Some(&src));
            self.ext_dc_src = Some(src);
        } else if let (Some(mgr), Some(dev)) = (self.wlr_dc_mgr.as_ref(), self.wlr_dc_dev.as_ref())
        {
            let src = mgr.create_data_source(qh, ());
            src.offer(mime.clone());
            if mime.starts_with("text/plain") {
                for extra in TEXT_MIMES {
                    if *extra != mime {
                        src.offer((*extra).to_owned());
                    }
                }
            }
            dev.set_selection(Some(&src));
            self.wlr_dc_src = Some(src);
        }
    }

    fn spawn_clipboard_reader(&self, mime: String, rd: std::os::fd::OwnedFd) {
        let tx = self.host_tx.clone();
        let last_host = self.last_host_clip.clone();
        let _ = std::thread::Builder::new()
            .name("asl-clip-read".into())
            .spawn(move || {
                let mut file = std::fs::File::from(rd);
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                while buf.len() < MAX_CLIPBOARD_BYTES {
                    match file.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        Err(_) => return,
                    }
                }
                if !buf.is_empty() && buf != last_host {
                    let _ = tx.send(make_clipboard_changed(mime, buf));
                }
            });
    }
}

fn pick_preferred_mime(mimes: &[String]) -> Option<String> {
    for &wanted in TEXT_MIMES {
        if mimes.iter().any(|m| m == wanted) {
            return Some(wanted.to_owned());
        }
    }
    mimes.iter().find(|m| m.starts_with("text/")).cloned()
}

fn write_clipboard_fd(fd: std::os::fd::OwnedFd, data: Vec<u8>) {
    let _ = std::thread::Builder::new()
        .name("asl-clip-write".into())
        .spawn(move || {
            let mut file = std::fs::File::from(fd);
            let _ = file.write_all(&data);
        });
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
            "ext_data_control_manager_v1" if state.ext_dc_mgr.is_none() => {
                state.ext_dc_mgr = Some(reg.bind::<ExtDataControlManagerV1, _, _>(name, 1, qh, ()));
                state.bind_seat_protocols(qh);
            }
            "zwlr_data_control_manager_v1" if state.wlr_dc_mgr.is_none() => {
                state.wlr_dc_mgr =
                    Some(reg.bind::<ZwlrDataControlManagerV1, _, _>(name, version.min(2), qh, ()));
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
            }
            zwp_input_method_v2::Event::SurroundingText { text, cursor, .. } => {
                state.pending_surrounding = text;
                state.pending_cursor = cursor as usize;
            }
            zwp_input_method_v2::Event::ContentType { hint, purpose } => {
                state.pending_hint = wenum_to_u32(hint);
                state.pending_purpose = wenum_to_u32(purpose);
            }
            zwp_input_method_v2::Event::Done => {
                state.done_serial = state.done_serial.wrapping_add(1);
                let prev_active = state.active;
                state.active = state.pending_active;
                state.surrounding = std::mem::take(&mut state.pending_surrounding);
                state.cursor_byte = state.pending_cursor;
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

impl Dispatch<ExtDataControlManagerV1, ()> for WlState {
    fn event(
        _: &mut Self,
        _: &ExtDataControlManagerV1,
        _: <ExtDataControlManagerV1 as Proxy>::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtDataControlDeviceV1, ()> for WlState {
    fn event(
        state: &mut Self,
        _: &ExtDataControlDeviceV1,
        event: ext_data_control_device_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_data_control_device_v1::Event::DataOffer { id } => {
                state.ext_offers.insert(id.id().protocol_id(), Vec::new());
            }
            ext_data_control_device_v1::Event::Selection { id: Some(offer) } => {
                let mimes = state
                    .ext_offers
                    .remove(&offer.id().protocol_id())
                    .unwrap_or_default();
                if let Some(mime) = pick_preferred_mime(&mimes)
                    && let Ok((rd, wr)) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)
                {
                    offer.receive(mime.clone(), wr.as_fd());
                    drop(wr);
                    state.spawn_clipboard_reader(mime, rd);
                }
                offer.destroy();
            }
            ext_data_control_device_v1::Event::PrimarySelection { id: Some(offer) } => {
                state.ext_offers.remove(&offer.id().protocol_id());
                offer.destroy();
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(WlState, ExtDataControlDeviceV1, [
        ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ExtDataControlOfferV1, ()> for WlState {
    fn event(
        state: &mut Self,
        offer: &ExtDataControlOfferV1,
        event: ext_data_control_offer_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_data_control_offer_v1::Event::Offer { mime_type } = event
            && let Some(list) = state.ext_offers.get_mut(&offer.id().protocol_id())
        {
            list.push(mime_type);
        }
    }
}

impl Dispatch<ExtDataControlSourceV1, ()> for WlState {
    fn event(
        state: &mut Self,
        src: &ExtDataControlSourceV1,
        event: ext_data_control_source_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_data_control_source_v1::Event::Send { fd, .. } => {
                if let Some((_, data)) = state.our_clipboard.as_ref() {
                    write_clipboard_fd(fd, data.clone());
                }
            }
            ext_data_control_source_v1::Event::Cancelled => {
                src.destroy();
                if state.ext_dc_src.as_ref().is_some_and(|s| s == src) {
                    state.ext_dc_src = None;
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrDataControlManagerV1, ()> for WlState {
    fn event(
        _: &mut Self,
        _: &ZwlrDataControlManagerV1,
        _: <ZwlrDataControlManagerV1 as Proxy>::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrDataControlDeviceV1, ()> for WlState {
    fn event(
        state: &mut Self,
        _: &ZwlrDataControlDeviceV1,
        event: zwlr_data_control_device_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_data_control_device_v1::Event::DataOffer { id } => {
                state.wlr_offers.insert(id.id().protocol_id(), Vec::new());
            }
            zwlr_data_control_device_v1::Event::Selection { id: Some(offer) } => {
                let mimes = state
                    .wlr_offers
                    .remove(&offer.id().protocol_id())
                    .unwrap_or_default();
                if let Some(mime) = pick_preferred_mime(&mimes)
                    && let Ok((rd, wr)) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)
                {
                    offer.receive(mime.clone(), wr.as_fd());
                    drop(wr);
                    state.spawn_clipboard_reader(mime, rd);
                }
                offer.destroy();
            }
            zwlr_data_control_device_v1::Event::PrimarySelection { id: Some(offer) } => {
                state.wlr_offers.remove(&offer.id().protocol_id());
                offer.destroy();
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(WlState, ZwlrDataControlDeviceV1, [
        zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ZwlrDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ZwlrDataControlOfferV1, ()> for WlState {
    fn event(
        state: &mut Self,
        offer: &ZwlrDataControlOfferV1,
        event: zwlr_data_control_offer_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_data_control_offer_v1::Event::Offer { mime_type } = event
            && let Some(list) = state.wlr_offers.get_mut(&offer.id().protocol_id())
        {
            list.push(mime_type);
        }
    }
}

impl Dispatch<ZwlrDataControlSourceV1, ()> for WlState {
    fn event(
        state: &mut Self,
        src: &ZwlrDataControlSourceV1,
        event: zwlr_data_control_source_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_data_control_source_v1::Event::Send { fd, .. } => {
                if let Some((_, data)) = state.our_clipboard.as_ref() {
                    write_clipboard_fd(fd, data.clone());
                }
            }
            zwlr_data_control_source_v1::Event::Cancelled => {
                src.destroy();
                if state.wlr_dc_src.as_ref().is_some_and(|s| s == src) {
                    state.wlr_dc_src = None;
                }
            }
            _ => {}
        }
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
