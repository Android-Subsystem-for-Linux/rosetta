//! `wl_seat` v9 (`wl_keyboard` with pure-Rust `kbvm`, `wl_touch`), focus management,
//! and compositor hotkey handling (`Alt+F4`, `Alt+Tab`).

use std::collections::{HashMap, HashSet};
use std::os::fd::{AsFd, OwnedFd};

use kbvm::state_machine::{Direction, Event as KbEvent, State as KbState, StateMachine};
use kbvm::{Components, Keycode, ModifierMask};
use log::warn;
use wayland_protocols::wp::pointer_constraints::zv1::server::zwp_locked_pointer_v1::ZwpLockedPointerV1;
use wayland_protocols::wp::relative_pointer::zv1::server::zwp_relative_pointer_v1::ZwpRelativePointerV1;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    backend::ClientId,
    protocol::{
        wl_keyboard::{self, KeyState, KeymapFormat, WlKeyboard},
        wl_pointer::WlPointer,
        wl_seat::{self, Capability, WlSeat},
        wl_touch::{self, WlTouch},
    },
};

use super::buffer::create_sealed_memfd;
use super::input_decode::{DecodedInput, InputDecoder, KEY_F4, KEY_TAB};
use super::pointer::{
    deactivate_pointer_lock_for_surface, handle_pointer_button, handle_pointer_scroll,
    send_relative_motion, update_pointer_focus_and_motion,
};
use super::shell::{self, surface_origin};
use super::state::CompositorState;
use super::surface::{SurfaceId, SurfaceRole};

const SEAT_NAME: &str = "seat0";
const KEYMAP_BYTES: &[u8] = include_bytes!("keymap_us.xkb");

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LockedPointerId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorMode {
    DefaultArrow,
    Hidden,
    Surface {
        surface_id: SurfaceId,
        hotspot_x: i32,
        hotspot_y: i32,
    },
}

pub(super) struct LockedPointerData {
    pub(super) client_id: ClientId,
    pub(super) surface_id: SurfaceId,
    pub(super) resource: ZwpLockedPointerV1,
    pub(super) active: bool,
}

pub struct SeatState {
    pub decoder: InputDecoder,
    pub pointers: Vec<WlPointer>,
    pub keyboards: Vec<WlKeyboard>,
    pub touches: Vec<WlTouch>,
    pub rel_pointers: Vec<ZwpRelativePointerV1>,
    pub(super) locked_pointers: HashMap<LockedPointerId, LockedPointerData>,
    pub(super) active_lock: Option<LockedPointerId>,
    pub pointer_x: f64,
    pub pointer_y: f64,
    pub pointer_visible: bool,
    pub cursor_mode: CursorMode,
    pub pointer_focus: Option<SurfaceId>,
    pub keyboard_focus: Option<SurfaceId>,
    pressed_keys: Vec<u32>,
    touch_slots: HashMap<usize, (i32, SurfaceId)>,
    keymap_fd: Option<OwnedFd>,
    keymap_size: u32,
    kb_machine: StateMachine,
    kb_state: KbState,
    kb_components: Components,
    kb_events_scratch: Vec<KbEvent>,
}

impl SeatState {
    pub fn new() -> Result<Self, String> {
        let mut ctx_builder = kbvm::xkb::Context::builder();
        ctx_builder.enable_default_includes(false);
        ctx_builder.enable_environment(false);
        let ctx = ctx_builder.build();
        let mut diagnostics = Vec::new();
        let keymap = ctx
            .keymap_from_bytes(&mut diagnostics, None, KEYMAP_BYTES)
            .map_err(|e| format!("compile embedded XKB keymap: {e:?}"))?;
        let mut formatted = format!("{}\0", keymap.format());
        let keymap_size = formatted.len() as u32;
        let keymap_fd = match create_sealed_memfd("asl-keymap", formatted.as_bytes()) {
            Ok(fd) => Some(fd),
            Err(err) => {
                warn!("failed to create keymap memfd: {err}");
                None
            }
        };
        formatted.clear();
        let kb_machine = keymap.to_builder().build_state_machine();
        let kb_state = kb_machine.create_state();

        Ok(Self {
            decoder: InputDecoder::new(),
            pointers: Vec::new(),
            keyboards: Vec::new(),
            touches: Vec::new(),
            rel_pointers: Vec::new(),
            locked_pointers: HashMap::new(),
            active_lock: None,
            pointer_x: 0.0,
            pointer_y: 0.0,
            pointer_visible: false,
            cursor_mode: CursorMode::DefaultArrow,
            pointer_focus: None,
            keyboard_focus: None,
            pressed_keys: Vec::new(),
            touch_slots: HashMap::new(),
            keymap_fd,
            keymap_size,
            kb_machine,
            kb_state,
            kb_components: Components::default(),
            kb_events_scratch: Vec::new(),
        })
    }

    pub fn is_pointer_locked(&self) -> bool {
        self.active_lock.is_some()
    }

    pub fn modifiers_raw(&self) -> (u32, u32, u32, u32) {
        (
            self.kb_components.mods_pressed.0,
            self.kb_components.mods_latched.0,
            self.kb_components.mods_locked.0,
            self.kb_components.group_locked.0,
        )
    }

    fn send_keymap_to(&self, kbd: &WlKeyboard) {
        if let Some(fd) = &self.keymap_fd {
            kbd.keymap(KeymapFormat::XkbV1, fd.as_fd(), self.keymap_size);
        }
        if kbd.version() >= 4 {
            kbd.repeat_info(25, 400);
        }
    }
}

pub fn handle_input_batch(state: &mut CompositorState, raw: &[u8]) {
    let mut events = Vec::new();
    state.seat.decoder.decode_batch(raw, &mut events);
    for ev in events {
        dispatch_decoded_input(state, ev);
    }
}

fn dispatch_decoded_input(state: &mut CompositorState, ev: DecodedInput) {
    let lw = f64::from(state.output.config.logical_width());
    let lh = f64::from(state.output.config.logical_height());
    match ev {
        DecodedInput::PointerAbs {
            x_norm,
            y_norm,
            time_ms,
        } => {
            if state.seat.is_pointer_locked() {
                return;
            }
            state.seat.pointer_x = (x_norm * lw).clamp(0.0, (lw - 1.0).max(0.0));
            state.seat.pointer_y = (y_norm * lh).clamp(0.0, (lh - 1.0).max(0.0));
            state.seat.pointer_visible = true;
            update_pointer_focus_and_motion(state, time_ms);
            state.mark_scene_dirty();
        }
        DecodedInput::PointerRel { dx, dy, time_ms } => {
            send_relative_motion(state, dx, dy, time_ms);
            if !state.seat.is_pointer_locked() {
                state.seat.pointer_x = (state.seat.pointer_x + dx).clamp(0.0, (lw - 1.0).max(0.0));
                state.seat.pointer_y = (state.seat.pointer_y + dy).clamp(0.0, (lh - 1.0).max(0.0));
                state.seat.pointer_visible = true;
                update_pointer_focus_and_motion(state, time_ms);
                state.mark_scene_dirty();
            }
        }
        DecodedInput::PointerButton {
            button,
            pressed,
            time_ms,
        } => handle_pointer_button(state, button, pressed, time_ms),
        DecodedInput::PointerScroll {
            v_120,
            h_120,
            time_ms,
        } => handle_pointer_scroll(state, v_120, h_120, time_ms),
        DecodedInput::Key {
            evdev_code,
            pressed,
            time_ms,
        } => handle_key(state, evdev_code, pressed, time_ms),
        DecodedInput::TouchDown {
            slot,
            id,
            x_norm,
            y_norm,
            time_ms,
        } => handle_touch_down(state, slot, id, x_norm * lw, y_norm * lh, time_ms),
        DecodedInput::TouchMotion {
            slot,
            x_norm,
            y_norm,
            time_ms,
        } => handle_touch_motion(state, slot, x_norm * lw, y_norm * lh, time_ms),
        DecodedInput::TouchUp { slot, time_ms } => handle_touch_up(state, slot, time_ms),
        DecodedInput::TouchCancel => handle_touch_cancel(state),
        DecodedInput::TouchFrame => handle_touch_frame(state),
    }
}

fn handle_key(state: &mut CompositorState, evdev_code: u32, pressed: bool, time_ms: u32) {
    if pressed {
        if !state.seat.pressed_keys.contains(&evdev_code) {
            state.seat.pressed_keys.push(evdev_code);
        }
    } else {
        state.seat.pressed_keys.retain(|&k| k != evdev_code);
    }

    // Advance pure-Rust `kbvm` XKB state machine and collect modifier transitions.
    let dir = if pressed {
        Direction::Down
    } else {
        Direction::Up
    };
    state.seat.kb_events_scratch.clear();
    state.seat.kb_machine.handle_key(
        &mut state.seat.kb_state,
        &mut state.seat.kb_events_scratch,
        Keycode::from_evdev(evdev_code),
        dir,
    );
    let mut mods_changed = false;
    for ev in state.seat.kb_events_scratch.drain(..) {
        if state.seat.kb_components.apply_event(ev) {
            mods_changed = true;
        }
    }

    // Compositor shortcuts: Alt+F4 closes focused window; Alt+Tab cycles when >= 2 windows.
    let alt_held = (state.seat.kb_components.mods.0 & ModifierMask::ALT.0) != 0;
    if pressed && alt_held && evdev_code == KEY_F4 {
        shell::close_focused(state);
        return;
    }
    if pressed && alt_held && evdev_code == KEY_TAB && state.shell.mapped_toplevel_count() >= 2 {
        shell::cycle_focus(state);
        return;
    }

    let Some(sid) = state.seat.keyboard_focus else {
        return;
    };
    let Some(cid) = state.surfaces.get(&sid).map(|s| s.client_id.clone()) else {
        return;
    };
    let key_serial = state.next_serial();
    let mod_serial = if mods_changed { state.next_serial() } else { 0 };
    let (depressed, latched, locked, group) = state.seat.modifiers_raw();
    let key_state = if pressed {
        KeyState::Pressed
    } else {
        KeyState::Released
    };
    for kbd in &state.seat.keyboards {
        if kbd.is_alive() && kbd.client().is_some_and(|c| c.id() == cid) {
            kbd.key(key_serial, time_ms, evdev_code, key_state);
            if mods_changed {
                kbd.modifiers(mod_serial, depressed, latched, locked, group);
            }
        }
    }
}

fn handle_touch_down(
    state: &mut CompositorState,
    slot: usize,
    id: i32,
    lx: f64,
    ly: f64,
    time_ms: u32,
) {
    let Some((sid, local_x, local_y)) = shell::hit_test(state, lx, ly) else {
        return;
    };
    state.seat.pointer_visible = false;
    focus_surface_root_toplevel(state, sid);
    state.seat.touch_slots.insert(slot, (id, sid));
    let Some((cid, surf_res)) = state
        .surfaces
        .get(&sid)
        .map(|s| (s.client_id.clone(), s.resource.clone()))
    else {
        return;
    };
    let serial = state.next_serial();
    for t in &state.seat.touches {
        if t.is_alive() && t.client().is_some_and(|c| c.id() == cid) {
            t.down(serial, time_ms, &surf_res, id, local_x, local_y);
        }
    }
    state.mark_scene_dirty();
}

fn handle_touch_motion(state: &CompositorState, slot: usize, lx: f64, ly: f64, time_ms: u32) {
    let Some(&(id, sid)) = state.seat.touch_slots.get(&slot) else {
        return;
    };
    let Some(cid) = state.surfaces.get(&sid).map(|s| s.client_id.clone()) else {
        return;
    };
    let (ox, oy) = surface_origin(state, sid);
    let local_x = lx - f64::from(ox);
    let local_y = ly - f64::from(oy);
    for t in &state.seat.touches {
        if t.is_alive() && t.client().is_some_and(|c| c.id() == cid) {
            t.motion(time_ms, id, local_x, local_y);
        }
    }
}

fn handle_touch_up(state: &mut CompositorState, slot: usize, time_ms: u32) {
    let Some((id, sid)) = state.seat.touch_slots.remove(&slot) else {
        return;
    };
    let Some(cid) = state.surfaces.get(&sid).map(|s| s.client_id.clone()) else {
        return;
    };
    let serial = state.next_serial();
    for t in &state.seat.touches {
        if t.is_alive() && t.client().is_some_and(|c| c.id() == cid) {
            t.up(serial, time_ms, id);
        }
    }
}

fn handle_touch_cancel(state: &mut CompositorState) {
    let cids: HashSet<ClientId> = state
        .seat
        .touch_slots
        .drain()
        .filter_map(|(_, (_, sid))| state.surfaces.get(&sid).map(|s| s.client_id.clone()))
        .collect();
    for t in &state.seat.touches {
        if t.is_alive() && t.client().is_some_and(|c| cids.contains(&c.id())) {
            t.cancel();
        }
    }
}

fn handle_touch_frame(state: &CompositorState) {
    for t in &state.seat.touches {
        if t.is_alive() {
            t.frame();
        }
    }
}

pub(super) fn focus_surface_root_toplevel(state: &mut CompositorState, mut sid: SurfaceId) {
    for _ in 0..16 {
        let Some(role) = state.surfaces.get(&sid).map(|s| s.role) else {
            return;
        };
        match role {
            SurfaceRole::Toplevel(tid) => {
                shell::focus_toplevel(state, tid);
                return;
            }
            SurfaceRole::Subsurface(sub_id) => {
                if let Some(sub) = state.subsurfaces.get(&sub_id) {
                    sid = sub.parent_id;
                } else {
                    return;
                }
            }
            SurfaceRole::Popup(pid) => {
                if let Some(p) = state.shell.popups.get(&pid)
                    && let Some(ps) = p.parent_surface_id
                {
                    sid = ps;
                } else {
                    return;
                }
            }
            SurfaceRole::Layer(_) => {
                set_keyboard_focus(state, Some(sid));
                return;
            }
            SurfaceRole::None | SurfaceRole::Cursor | SurfaceRole::DragIcon => return,
        }
    }
}

pub fn set_keyboard_focus(state: &mut CompositorState, next: Option<SurfaceId>) {
    if state.seat.keyboard_focus == next {
        return;
    }
    let old = state.seat.keyboard_focus.take();
    if let Some(old_sid) = old
        && let Some((cid, surf_res)) = state
            .surfaces
            .get(&old_sid)
            .map(|s| (s.client_id.clone(), s.resource.clone()))
    {
        let serial = state.next_serial();
        for kbd in &state.seat.keyboards {
            if kbd.is_alive() && kbd.client().is_some_and(|c| c.id() == cid) {
                kbd.leave(serial, &surf_res);
            }
        }
    }

    state.seat.keyboard_focus = next;
    if let Some(new_sid) = next
        && let Some((cid, surf_res)) = state
            .surfaces
            .get(&new_sid)
            .map(|s| (s.client_id.clone(), s.resource.clone()))
    {
        let enter_serial = state.next_serial();
        let mod_serial = state.next_serial();
        let keys_bytes: Vec<u8> = state
            .seat
            .pressed_keys
            .iter()
            .flat_map(|k| k.to_ne_bytes())
            .collect();
        let (depressed, latched, locked, group) = state.seat.modifiers_raw();
        for kbd in &state.seat.keyboards {
            if kbd.is_alive() && kbd.client().is_some_and(|c| c.id() == cid) {
                kbd.enter(enter_serial, &surf_res, keys_bytes.clone());
                kbd.modifiers(mod_serial, depressed, latched, locked, group);
            }
        }
        super::clipboard::send_selection_to_client(state, &cid);
    }
    super::ime::set_focus(state, next);
}

pub fn on_surface_destroyed(state: &mut CompositorState, sid: SurfaceId) {
    if state.seat.pointer_focus == Some(sid) {
        deactivate_pointer_lock_for_surface(state, sid);
        state.seat.pointer_focus = None;
    }
    if state.seat.keyboard_focus == Some(sid) {
        set_keyboard_focus(state, None);
    }
    if matches!(state.seat.cursor_mode, CursorMode::Surface { surface_id, .. } if surface_id == sid)
    {
        state.seat.cursor_mode = CursorMode::DefaultArrow;
    }
    state.seat.touch_slots.retain(|_, (_, s)| *s != sid);
}

pub fn cleanup_client(state: &mut CompositorState, client_id: &ClientId) {
    state
        .seat
        .pointers
        .retain(|r| r.client().is_some_and(|c| &c.id() != client_id));
    state
        .seat
        .keyboards
        .retain(|r| r.client().is_some_and(|c| &c.id() != client_id));
    state
        .seat
        .touches
        .retain(|r| r.client().is_some_and(|c| &c.id() != client_id));
    state
        .seat
        .rel_pointers
        .retain(|r| r.client().is_some_and(|c| &c.id() != client_id));
    let had_active_lock = state
        .seat
        .active_lock
        .and_then(|id| state.seat.locked_pointers.get(&id))
        .is_some_and(|lp| &lp.client_id == client_id);
    state
        .seat
        .locked_pointers
        .retain(|_, lp| &lp.client_id != client_id);
    if had_active_lock {
        state.seat.active_lock = None;
        state.events.on_pointer_lock(false);
    }
}

// ---------------------------------------------------------------------------
// Dispatch implementations
// ---------------------------------------------------------------------------

impl GlobalDispatch<WlSeat, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WlSeat>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let seat = data_init.init(resource, ());
        seat.capabilities(Capability::Pointer | Capability::Keyboard | Capability::Touch);
        if seat.version() >= 2 {
            seat.name(SEAT_NAME.to_string());
        }
    }
}

impl Dispatch<WlSeat, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &WlSeat,
        request: wl_seat::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_seat::Request::GetPointer { id } => {
                let p = data_init.init(id, ());
                state.seat.pointers.push(p);
            }
            wl_seat::Request::GetKeyboard { id } => {
                let kbd = data_init.init(id, ());
                state.seat.send_keymap_to(&kbd);
                if let Some(surf_res) = state.seat.keyboard_focus.and_then(|sid| {
                    state
                        .surfaces
                        .get(&sid)
                        .filter(|s| s.client_id == client.id())
                        .map(|s| s.resource.clone())
                }) {
                    let (enter_s, mod_s) = (state.next_serial(), state.next_serial());
                    let keys: Vec<u8> = state
                        .seat
                        .pressed_keys
                        .iter()
                        .flat_map(|k| k.to_ne_bytes())
                        .collect();
                    let (d, la, lo, g) = state.seat.modifiers_raw();
                    kbd.enter(enter_s, &surf_res, keys);
                    kbd.modifiers(mod_s, d, la, lo, g);
                }
                state.seat.keyboards.push(kbd);
            }
            wl_seat::Request::GetTouch { id } => state.seat.touches.push(data_init.init(id, ())),
            _ => {}
        }
    }
}

impl Dispatch<WlKeyboard, ()> for CompositorState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WlKeyboard,
        _: wl_keyboard::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(state: &mut Self, _: ClientId, resource: &WlKeyboard, _: &()) {
        state.seat.keyboards.retain(|k| k != resource);
    }
}

impl Dispatch<WlTouch, ()> for CompositorState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WlTouch,
        _: wl_touch::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(state: &mut Self, _: ClientId, resource: &WlTouch, _: &()) {
        state.seat.touches.retain(|t| t != resource);
    }
}
