//! Bidirectional Android clipboard, primary selection, `zwlr_data_control_manager_v1`,
//! `ext_data_control_manager_v1`, and drag-and-drop backed by Smithay's selection subsystem
//! with non-blocking `calloop` pipe I/O and cached fallback when source clients exit.

use std::os::fd::{AsFd, OwnedFd};

use calloop::generic::Generic;
use calloop::{Interest, Mode, PostAction};
use log::warn;
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::io::{read, write};
use smithay::backend::input::{InputTime, TouchSlot};
use smithay::input::Seat;
use smithay::input::dnd::{DnDGrab, DndGrabHandler, DndTarget, GrabType, Source};
use smithay::input::pointer::{Focus, MotionEvent as PointerMotionEvent};
use smithay::input::touch::MotionEvent as TouchMotionEvent;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Serial};
use smithay::wayland::selection::data_device::{
    DataDeviceHandler, DataDeviceState, WaylandDndGrabHandler,
    request_data_device_client_selection, set_data_device_selection,
};
use smithay::wayland::selection::ext_data_control;
use smithay::wayland::selection::primary_selection::{
    PrimarySelectionHandler, PrimarySelectionState,
};
use smithay::wayland::selection::wlr_data_control;
use smithay::wayland::selection::{SelectionHandler, SelectionSource, SelectionTarget};
use wayland_server::{DisplayHandle, Resource, backend::ClientId, protocol::wl_surface::WlSurface};

use super::state::CompositorState;

const MAX_CLIPBOARD_BYTES: usize = 8 * 1024 * 1024;
const TEXT_MIME_UTF8: &str = "text/plain;charset=utf-8";
const TEXT_MIME_PLAIN: &str = "text/plain";

#[derive(Clone, Debug)]
pub struct ClipboardSourceData {
    pub data: Vec<u8>,
}

#[derive(Clone, Copy, Debug)]
enum DndIconOrigin {
    Pointer,
    Touch { slot: TouchSlot, x: f64, y: f64 },
}

pub struct ClipboardBridgeState {
    pub data_device: DataDeviceState,
    pub primary_selection: PrimarySelectionState,
    pub wlr_data_control: wlr_data_control::DataControlState,
    pub ext_data_control: ext_data_control::DataControlState,
    pub dnd_icon: Option<WlSurface>,
    dnd_origin: Option<DndIconOrigin>,
    cached_fallback: Option<(String, Vec<u8>)>,
    owner_client: Option<ClientId>,
    host_owned: bool,
    selection_gen: u64,
}

impl ClipboardBridgeState {
    pub fn new(dh: &DisplayHandle) -> Self {
        let data_device = DataDeviceState::new::<CompositorState>(dh);
        let primary_selection = PrimarySelectionState::new::<CompositorState>(dh);
        let wlr_data_control = wlr_data_control::DataControlState::new::<CompositorState, _>(
            dh,
            Some(&primary_selection),
            |_| true,
        );
        let ext_data_control = ext_data_control::DataControlState::new::<CompositorState, _>(
            dh,
            Some(&primary_selection),
            |_| true,
        );
        Self {
            data_device,
            primary_selection,
            wlr_data_control,
            ext_data_control,
            dnd_icon: None,
            dnd_origin: None,
            cached_fallback: None,
            owner_client: None,
            host_owned: false,
            selection_gen: 0,
        }
    }

    pub fn dnd_icon_pos(&self, pointer_x: f64, pointer_y: f64) -> (f64, f64) {
        match self.dnd_origin {
            Some(DndIconOrigin::Touch { x, y, .. }) => (x, y),
            _ => (pointer_x, pointer_y),
        }
    }

    pub fn update_touch_dnd_pos(&mut self, slot: TouchSlot, x: f64, y: f64) -> bool {
        if let Some(DndIconOrigin::Touch {
            slot: active_slot,
            x: cur_x,
            y: cur_y,
        }) = &mut self.dnd_origin
            && *active_slot == slot
        {
            *cur_x = x;
            *cur_y = y;
            return self.dnd_icon.is_some();
        }
        false
    }
}

pub fn set_host_clipboard(state: &mut CompositorState, mime_type: String, data: Vec<u8>) {
    state.clipboard.selection_gen = state.clipboard.selection_gen.wrapping_add(1);
    state.clipboard.host_owned = true;
    state.clipboard.owner_client = None;
    state.clipboard.cached_fallback = Some((mime_type.clone(), data.clone()));

    let mut mimes = vec![mime_type.clone()];
    if mime_type == TEXT_MIME_UTF8 {
        mimes.push(TEXT_MIME_PLAIN.to_string());
        mimes.push("UTF8_STRING".to_string());
    }
    let seat = state.seat.seat.clone();
    set_data_device_selection(&state.dh, &seat, mimes, ClipboardSourceData { data });
}

/// Promotes the cached client clipboard copy to a compositor-owned selection when the client
/// owning the active clipboard disconnects (Smithay clears `clipboard_selection` on destroy
/// without invoking `SelectionHandler::new_selection`).
pub fn on_client_disconnected(state: &mut CompositorState, client_id: &ClientId) {
    if state.clipboard.host_owned || state.clipboard.owner_client.as_ref() != Some(client_id) {
        return;
    }
    state.clipboard.owner_client = None;
    if let Some((mime_type, data)) = state.clipboard.cached_fallback.clone() {
        set_host_clipboard(state, mime_type, data);
    }
}

pub fn on_surface_destroyed(state: &mut CompositorState, surface: &WlSurface) {
    if state
        .clipboard
        .dnd_icon
        .as_ref()
        .is_some_and(|s| s.id() == surface.id())
    {
        state.clipboard.dnd_icon = None;
        state.clipboard.dnd_origin = None;
    }
}

fn pick_text_mime(mimes: &[String]) -> Option<String> {
    mimes
        .iter()
        .find(|m| m.as_str() == TEXT_MIME_UTF8)
        .or_else(|| mimes.iter().find(|m| m.as_str() == TEXT_MIME_PLAIN))
        .or_else(|| mimes.iter().find(|m| m.starts_with("text/")))
        .cloned()
}

fn set_nonblocking(fd: &OwnedFd) {
    if let Ok(flags) = fcntl_getfl(fd) {
        let _ = fcntl_setfl(fd, flags | OFlags::NONBLOCK);
    }
}

fn spawn_nonblocking_pipe_write(state: &CompositorState, fd: OwnedFd, data: Vec<u8>) {
    set_nonblocking(&fd);
    let mut offset = 0usize;
    while offset < data.len() {
        match write(&fd, &data[offset..]) {
            Ok(0) => return,
            Ok(n) => offset += n,
            Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => break,
            Err(_) => return,
        }
    }
    if offset >= data.len() {
        return;
    }
    let source = Generic::new(fd, Interest::WRITE, Mode::Level);
    let _ = state
        .loop_handle
        .insert_source(source, move |_ready, fd, _state| {
            while offset < data.len() {
                match write(fd.as_fd(), &data[offset..]) {
                    Ok(0) => return Ok(PostAction::Remove),
                    Ok(n) => offset += n,
                    Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => {
                        return Ok(PostAction::Continue);
                    }
                    Err(_) => return Ok(PostAction::Remove),
                }
            }
            Ok(PostAction::Remove)
        });
}

fn create_cloexec_pipe() -> rustix::io::Result<(OwnedFd, OwnedFd)> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let (r, w) = rustix::pipe::pipe()?;
        let _ = rustix::io::fcntl_setfd(&r, rustix::io::FdFlags::CLOEXEC);
        let _ = rustix::io::fcntl_setfd(&w, rustix::io::FdFlags::CLOEXEC);
        Ok((r, w))
    }
}

fn read_client_selection_async(
    state: &mut CompositorState,
    seat: &Seat<CompositorState>,
    mime: String,
    sel_gen: u64,
) {
    if state.clipboard.selection_gen != sel_gen {
        return;
    }
    let Ok((read_fd, write_fd)) = create_cloexec_pipe() else {
        warn!("pipe() failed for clipboard read");
        return;
    };
    set_nonblocking(&read_fd);
    set_nonblocking(&write_fd);
    if request_data_device_client_selection(seat, mime.clone(), write_fd).is_err() {
        return;
    }

    let mut buf = Vec::new();
    let source = Generic::new(read_fd, Interest::READ, Mode::Level);
    let _ = state
        .loop_handle
        .insert_source(source, move |_ready, fd, comp_state| {
            let mut chunk = [0u8; 8192];
            loop {
                match read(fd.as_fd(), &mut chunk) {
                    Ok(0) => {
                        if comp_state.clipboard.selection_gen == sel_gen {
                            let data = std::mem::take(&mut buf);
                            comp_state.clipboard.cached_fallback =
                                Some((mime.clone(), data.clone()));
                            comp_state.events.on_clipboard(mime.clone(), data.clone());
                            // Source client may exit after writing the pipe before EOF fires here;
                            // promote immediately so Wayland pastes still succeed.
                            if !comp_state.clipboard.host_owned
                                && comp_state.clipboard.owner_client.is_none()
                            {
                                set_host_clipboard(comp_state, mime.clone(), data);
                            }
                        }
                        return Ok(PostAction::Remove);
                    }
                    Ok(n) => {
                        let remaining = MAX_CLIPBOARD_BYTES.saturating_sub(buf.len());
                        if remaining == 0 {
                            return Ok(PostAction::Remove);
                        }
                        buf.extend_from_slice(&chunk[..n.min(remaining)]);
                    }
                    Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => {
                        return Ok(PostAction::Continue);
                    }
                    Err(_) => return Ok(PostAction::Remove),
                }
            }
        });
}

// ---------------------------------------------------------------------------
// Smithay selection & DnD handler implementations
// ---------------------------------------------------------------------------

impl SelectionHandler for CompositorState {
    type SelectionUserData = ClipboardSourceData;

    fn new_selection(
        &mut self,
        ty: SelectionTarget,
        source: Option<SelectionSource>,
        seat: Seat<Self>,
    ) {
        if ty != SelectionTarget::Clipboard {
            return;
        }
        self.clipboard.selection_gen = self.clipboard.selection_gen.wrapping_add(1);
        let sel_gen = self.clipboard.selection_gen;
        self.clipboard.host_owned = false;
        self.clipboard.cached_fallback = None;

        let Some(src) = source else {
            self.clipboard.owner_client = None;
            return;
        };
        self.clipboard.owner_client = src.client().map(|c| c.id());
        let mimes = src.mime_types();
        if let Some(mime) = pick_text_mime(&mimes) {
            // Smithay invokes `new_selection` right before writing `seat_data`'s active selection,
            // so defer `request_data_device_client_selection` to the end of the current loop tick.
            self.loop_handle.insert_idle(move |st| {
                read_client_selection_async(st, &seat, mime, sel_gen);
            });
        }
    }

    fn send_selection(
        &mut self,
        _ty: SelectionTarget,
        _mime_type: String,
        fd: OwnedFd,
        _seat: Seat<Self>,
        user_data: &Self::SelectionUserData,
    ) {
        spawn_nonblocking_pipe_write(self, fd, user_data.data.clone());
    }
}

impl DataDeviceHandler for CompositorState {
    fn data_device_state(&mut self) -> &mut DataDeviceState {
        &mut self.clipboard.data_device
    }
}

impl WaylandDndGrabHandler for CompositorState {
    fn dnd_requested<S: Source>(
        &mut self,
        source: S,
        icon: Option<WlSurface>,
        seat: Seat<Self>,
        serial: Serial,
        type_: GrabType,
    ) {
        match type_ {
            GrabType::Pointer => {
                let Some(ptr) = seat.get_pointer() else {
                    source.cancel();
                    return;
                };
                let Some(start_data) = ptr.grab_start_data() else {
                    source.cancel();
                    return;
                };
                let focus = start_data.focus.clone();
                let location = start_data.location;
                self.clipboard.dnd_icon = icon;
                self.clipboard.dnd_origin = Some(DndIconOrigin::Pointer);
                let grab = DnDGrab::new_pointer(&self.dh, start_data, source, seat);
                ptr.set_grab(self, grab, serial, Focus::Clear);
                // Emit initial `wl_data_device.enter` on the origin surface immediately so clients
                // receive the drag offer before the first pointer movement.
                ptr.motion(
                    self,
                    focus,
                    &PointerMotionEvent {
                        location,
                        serial: SERIAL_COUNTER.next_serial(),
                        time: InputTime::now(),
                    },
                );
                self.mark_scene_dirty();
            }
            GrabType::Touch => {
                let Some(touch) = seat.get_touch() else {
                    source.cancel();
                    return;
                };
                let Some(start_data) = touch.grab_start_data() else {
                    source.cancel();
                    return;
                };
                let focus = start_data.focus.clone();
                let slot = start_data.slot;
                let location = start_data.location;
                self.clipboard.dnd_icon = icon;
                self.clipboard.dnd_origin = Some(DndIconOrigin::Touch {
                    slot,
                    x: location.x,
                    y: location.y,
                });
                let grab = DnDGrab::new_touch(&self.dh, start_data, source, seat);
                touch.set_grab(self, grab, serial);
                touch.motion(
                    self,
                    focus,
                    &TouchMotionEvent {
                        slot,
                        location,
                        time: InputTime::now(),
                    },
                );
                self.mark_scene_dirty();
            }
        }
    }
}

impl DndGrabHandler for CompositorState {
    fn dropped(
        &mut self,
        _target: Option<DndTarget<'_, Self>>,
        _validated: bool,
        _seat: Seat<Self>,
        _location: Point<f64, Logical>,
    ) {
        self.clipboard.dnd_icon = None;
        self.clipboard.dnd_origin = None;
        self.mark_scene_dirty();
    }

    fn cancelled(&mut self, _seat: Seat<Self>, _location: Point<f64, Logical>) {
        self.clipboard.dnd_icon = None;
        self.clipboard.dnd_origin = None;
        self.mark_scene_dirty();
    }
}

impl PrimarySelectionHandler for CompositorState {
    fn primary_selection_state(&mut self) -> &mut PrimarySelectionState {
        &mut self.clipboard.primary_selection
    }
}

impl wlr_data_control::DataControlHandler for CompositorState {
    fn data_control_state(&mut self) -> &mut wlr_data_control::DataControlState {
        &mut self.clipboard.wlr_data_control
    }
}

impl ext_data_control::DataControlHandler for CompositorState {
    fn data_control_state(&mut self) -> &mut ext_data_control::DataControlState {
        &mut self.clipboard.ext_data_control
    }
}
