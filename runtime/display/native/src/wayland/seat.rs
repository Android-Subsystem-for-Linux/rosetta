//! `wl_seat` v9 (`wl_pointer`, `wl_keyboard` with `libxkbcommon`, `wl_touch`) input routing and
//! core Smithay `SeatHandler` integration. Extension handlers (pointer constraints, idle inhibit,
//! text-input IME) live in `seat_ext.rs`.

use std::collections::{HashMap, HashSet};

use smithay::backend::input::{
    Axis, AxisSource, ButtonState, InputTime, KeyState, Keycode, TouchSlot,
};
use smithay::input::keyboard::{FilterResult, KeyboardHandle};
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, CursorImageStatus, MotionEvent, PointerHandle, RelativeMotionEvent,
};
use smithay::input::tablet::TabletSeatHandler;
use smithay::input::touch::{DownEvent, MotionEvent as TouchMotionEvent, TouchHandle, UpEvent};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::utils::{Point, SERIAL_COUNTER};
use smithay::wayland::cursor_shape::CursorShapeManagerState;
use smithay::wayland::idle_inhibit::IdleInhibitManagerState;
use smithay::wayland::pointer_constraints::PointerConstraintsState;
use smithay::wayland::pointer_gestures::PointerGesturesState;
use smithay::wayland::relative_pointer::RelativePointerManagerState;
use smithay::wayland::selection::data_device::set_data_device_focus;
use smithay::wayland::selection::primary_selection::set_primary_focus;
use smithay::wayland::text_input::{TextInputManagerState, TextInputSeat};
use wayland_server::{DisplayHandle, Resource, protocol::wl_surface::WlSurface};

use super::grab;
use super::input_decode::{BTN_LEFT, BTN_RIGHT, DecodedInput, InputDecoder};
use super::layout::{self, HitResult, surface_origin};
use super::seat_ext::{
    clamp_pointer_to_active_confine, maybe_activate_pointer_constraint,
    on_focus_changed_constraints, sync_ime_report,
};
use super::shell::{focus_surface_root_toplevel, surface_root_toplevel};
use super::ssd;
use super::state::CompositorState;
use super::surface_state::IRect;
use super::wm;

const SEAT_NAME: &str = "seat0";
const KEYMAP_STR: &str = include_str!("keymap_us.xkb");

pub struct SeatBridgeState {
    pub seat_state: SeatState<CompositorState>,
    pub seat: Seat<CompositorState>,
    pub pointer: PointerHandle<CompositorState>,
    pub keyboard: KeyboardHandle<CompositorState>,
    pub touch: TouchHandle<CompositorState>,
    _cursor_shape: CursorShapeManagerState,
    _relative_pointer: RelativePointerManagerState,
    _pointer_constraints: PointerConstraintsState,
    _pointer_gestures: PointerGesturesState,
    _idle_inhibit: IdleInhibitManagerState,
    _text_input: TextInputManagerState,
    pub decoder: InputDecoder,
    pub pointer_x: f64,
    pub pointer_y: f64,
    pub pointer_visible: bool,
    pub cursor_status: CursorImageStatus,
    pub(super) active_lock_surface: Option<WlSurface>,
    pub(super) idle_inhibited_surfaces: Vec<WlSurface>,
    pub(super) last_idle_inhibited: bool,
    pub(super) ime_active: bool,
    pub(super) ime_cursor_rect: IRect,
    pub(super) last_reported_ime: (bool, i32, i32, i32, i32),
    pub(super) intercepted_keys: HashSet<u32>,
    touch_slots: HashMap<usize, TouchSlot>,
}

impl SeatBridgeState {
    pub fn new(dh: &DisplayHandle) -> Result<Self, String> {
        let mut seat_state = SeatState::<CompositorState>::new();
        let mut seat = seat_state.new_wl_seat(dh, SEAT_NAME);
        let pointer = seat.add_pointer();
        let keyboard = seat
            .add_keyboard_from_string(KEYMAP_STR, 400, 25)
            .map_err(|e| format!("compile embedded XKB keymap: {e:?}"))?;
        let touch = seat.add_touch();
        seat.text_input().set_compositor_input_method(true);

        let cursor_shape = CursorShapeManagerState::new::<CompositorState>(dh);
        let relative_pointer = RelativePointerManagerState::new::<CompositorState>(dh);
        let pointer_constraints = PointerConstraintsState::new::<CompositorState>(dh);
        let pointer_gestures = PointerGesturesState::new::<CompositorState>(dh);
        let idle_inhibit = IdleInhibitManagerState::new::<CompositorState>(dh);
        let text_input = TextInputManagerState::new::<CompositorState>(dh);

        Ok(Self {
            seat_state,
            seat,
            pointer,
            keyboard,
            touch,
            _cursor_shape: cursor_shape,
            _relative_pointer: relative_pointer,
            _pointer_constraints: pointer_constraints,
            _pointer_gestures: pointer_gestures,
            _idle_inhibit: idle_inhibit,
            _text_input: text_input,
            decoder: InputDecoder::new(),
            pointer_x: 0.0,
            pointer_y: 0.0,
            pointer_visible: false,
            cursor_status: CursorImageStatus::default_named(),
            active_lock_surface: None,
            idle_inhibited_surfaces: Vec::new(),
            last_idle_inhibited: false,
            ime_active: false,
            ime_cursor_rect: IRect::default(),
            last_reported_ime: (false, 0, 0, 0, 0),
            intercepted_keys: HashSet::new(),
            touch_slots: HashMap::new(),
        })
    }

    pub fn is_pointer_locked(&self) -> bool {
        self.active_lock_surface.is_some()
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
            let raw_x = (x_norm * lw).clamp(0.0, (lw - 1.0).max(0.0));
            let raw_y = (y_norm * lh).clamp(0.0, (lh - 1.0).max(0.0));
            let (nx, ny) = clamp_pointer_to_active_confine(state, raw_x, raw_y);
            state.seat.pointer_x = nx;
            state.seat.pointer_y = ny;
            state.seat.pointer_visible = true;
            update_pointer_focus_and_motion(state, time_ms);
            state.mark_scene_dirty();
        }
        DecodedInput::PointerRel { dx, dy, time_ms } => {
            handle_pointer_relative(state, dx, dy, lw, lh, time_ms);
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
        DecodedInput::TouchFrame => {
            let touch = state.seat.touch.clone();
            touch.frame(state);
        }
    }
}

fn handle_pointer_relative(
    state: &mut CompositorState,
    dx: f64,
    dy: f64,
    lw: f64,
    lh: f64,
    time_ms: u32,
) {
    let time = InputTime::from_millis(time_ms);
    let pointer = state.seat.pointer.clone();
    if !state.seat.is_pointer_locked() {
        let raw_x = (state.seat.pointer_x + dx).clamp(0.0, (lw - 1.0).max(0.0));
        let raw_y = (state.seat.pointer_y + dy).clamp(0.0, (lh - 1.0).max(0.0));
        let (nx, ny) = clamp_pointer_to_active_confine(state, raw_x, raw_y);
        state.seat.pointer_x = nx;
        state.seat.pointer_y = ny;
        state.seat.pointer_visible = true;
        update_pointer_focus_and_motion(state, time_ms);
        state.mark_scene_dirty();
    }
    let focus = pointer.current_focus().map(|s| {
        let (ox, oy) = surface_origin(state, &s);
        (s, Point::from((f64::from(ox), f64::from(oy))))
    });
    pointer.relative_motion(
        state,
        focus,
        &RelativeMotionEvent {
            delta: Point::from((dx, dy)),
            delta_unaccel: Point::from((dx, dy)),
            time,
        },
    );
    pointer.frame(state);
}

pub(super) fn update_pointer_focus_and_motion(state: &mut CompositorState, time_ms: u32) {
    let px = state.seat.pointer_x;
    let py = state.seat.pointer_y;
    let location = Point::from((px, py));
    let time = InputTime::from_millis(time_ms);
    let pointer = state.seat.pointer.clone();

    if grab::is_pointer_wm_grab_active(state) {
        pointer.motion(
            state,
            None,
            &MotionEvent {
                location,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        pointer.frame(state);
        return;
    }

    let grabbed = pointer.is_grabbed();
    let detailed = layout::hit_test_detailed(state, px, py);
    let ssd_hit = if grabbed {
        None
    } else {
        match &detailed {
            Some(HitResult::Ssd(tid, part)) => Some((*tid, *part)),
            _ => None,
        }
    };
    ssd::update_hover(state, ssd_hit);

    let (focus, hit_local) = match detailed {
        Some(HitResult::Surface(surf, (ox, oy), lx, ly)) => (
            Some((surf.clone(), Point::from((f64::from(ox), f64::from(oy))))),
            Some((surf, lx, ly)),
        ),
        _ => (None, None),
    };

    pointer.motion(
        state,
        focus,
        &MotionEvent {
            location,
            serial: SERIAL_COUNTER.next_serial(),
            time,
        },
    );
    pointer.frame(state);

    if !grabbed
        && !state.seat.is_pointer_locked()
        && let Some((surf, lx, ly)) = hit_local
    {
        maybe_activate_pointer_constraint(state, &surf, &pointer, lx, ly);
    }
}

fn handle_pointer_button(state: &mut CompositorState, button: u32, pressed: bool, time_ms: u32) {
    let btn_state = if pressed {
        ButtonState::Pressed
    } else {
        ButtonState::Released
    };
    let pointer = state.seat.pointer.clone();
    let time = InputTime::from_millis(time_ms);

    let was_grabbed = pointer.is_grabbed();
    if grab::is_pointer_wm_grab_active(state) {
        pointer.button(
            state,
            &ButtonEvent {
                serial: SERIAL_COUNTER.next_serial(),
                time,
                button,
                state: btn_state,
            },
        );
        pointer.frame(state);
        if !pointer.is_grabbed() {
            update_pointer_focus_and_motion(state, time_ms);
        }
        return;
    }

    if !was_grabbed
        && !state.seat.is_pointer_locked()
        && intercept_unlocked_pointer_button(state, &pointer, button, pressed, time_ms, time)
    {
        return;
    }

    pointer.button(
        state,
        &ButtonEvent {
            serial: SERIAL_COUNTER.next_serial(),
            time,
            button,
            state: btn_state,
        },
    );
    pointer.frame(state);
    if was_grabbed && !pointer.is_grabbed() {
        update_pointer_focus_and_motion(state, time_ms);
    }
}

fn intercept_unlocked_pointer_button(
    state: &mut CompositorState,
    pointer: &PointerHandle<CompositorState>,
    button: u32,
    pressed: bool,
    time_ms: u32,
    time: InputTime,
) -> bool {
    let px = state.seat.pointer_x;
    let py = state.seat.pointer_y;
    let detailed = layout::hit_test_detailed(state, px, py);
    let ssd_hit = match &detailed {
        Some(HitResult::Ssd(tid, part)) => Some((*tid, *part)),
        _ => None,
    };
    if ssd::handle_pointer_button(state, ssd_hit, button, pressed, time_ms) {
        return true;
    }
    if pressed && let Some(HitResult::Surface(surf, (ox, oy), _, _)) = detailed {
        if state.seat.keyboard.modifier_state().alt
            && let Some(tid) = surface_root_toplevel(state, &surf)
        {
            let serial = SERIAL_COUNTER.next_serial();
            if button == BTN_LEFT {
                grab::start_pointer_move(state, tid, button, px, py, serial);
                return true;
            }
            if button == BTN_RIGHT {
                let edges = grab::quadrant_resize_edges(state, tid, px, py);
                grab::start_pointer_resize(state, tid, button, edges, px, py, serial);
                return true;
            }
        }
        focus_surface_root_toplevel(state, &surf);
        if pointer.current_focus().as_ref() != Some(&surf) {
            pointer.motion(
                state,
                Some((surf, Point::from((f64::from(ox), f64::from(oy))))),
                &MotionEvent {
                    location: Point::from((px, py)),
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                },
            );
        }
    }
    false
}

fn handle_pointer_scroll(state: &mut CompositorState, v_120: i32, h_120: i32, time_ms: u32) {
    let mut frame = AxisFrame::new(InputTime::from_millis(time_ms)).source(AxisSource::Wheel);
    if v_120 != 0 {
        frame = frame
            .v120(Axis::Vertical, v_120)
            .value(Axis::Vertical, f64::from(v_120) / 8.0);
    }
    if h_120 != 0 {
        frame = frame
            .v120(Axis::Horizontal, h_120)
            .value(Axis::Horizontal, f64::from(h_120) / 8.0);
    }
    let pointer = state.seat.pointer.clone();
    pointer.axis(state, frame);
    pointer.frame(state);
}

fn handle_key(state: &mut CompositorState, evdev_code: u32, pressed: bool, time_ms: u32) {
    let keyboard = state.seat.keyboard.clone();
    let key_state = if pressed {
        KeyState::Pressed
    } else {
        KeyState::Released
    };
    let serial = SERIAL_COUNTER.next_serial();
    let time = InputTime::from_millis(time_ms);
    // Smithay XKB expects evdev + 8 (X11 keycode offset) and subtracts 8 on wl_keyboard.key.
    keyboard.input(
        state,
        Keycode::new(evdev_code + 8),
        key_state,
        serial,
        time,
        |st, mods, _handle| {
            if pressed {
                if wm::handle_wm_shortcut(st, evdev_code, mods) {
                    st.seat.intercepted_keys.insert(evdev_code);
                    FilterResult::Intercept(())
                } else {
                    FilterResult::Forward
                }
            } else if st.seat.intercepted_keys.remove(&evdev_code) {
                FilterResult::Intercept(())
            } else {
                FilterResult::Forward
            }
        },
    );
}

fn handle_touch_down(
    state: &mut CompositorState,
    slot: usize,
    id: i32,
    lx: f64,
    ly: f64,
    time_ms: u32,
) {
    let touch_slot = TouchSlot::from(Some(id as u32));
    let touch = state.seat.touch.clone();
    if touch.is_grabbed() {
        state.seat.touch_slots.insert(slot, touch_slot);
        touch.down(
            state,
            None,
            &DownEvent {
                slot: touch_slot,
                location: Point::from((lx, ly)),
                serial: SERIAL_COUNTER.next_serial(),
                time: InputTime::from_millis(time_ms),
            },
        );
        return;
    }
    let Some(hit) = layout::hit_test_detailed(state, lx, ly) else {
        return;
    };
    state.seat.pointer_visible = false;
    state.seat.touch_slots.insert(slot, touch_slot);
    let (surf, (ox, oy)) = match hit {
        HitResult::Ssd(tid, part) => {
            ssd::handle_touch_down(state, tid, part, touch_slot, lx, ly);
            state.mark_scene_dirty();
            return;
        }
        HitResult::Surface(surf, orig, _, _) => (surf, orig),
    };
    focus_surface_root_toplevel(state, &surf);
    touch.down(
        state,
        Some((surf, Point::from((f64::from(ox), f64::from(oy))))),
        &DownEvent {
            slot: touch_slot,
            location: Point::from((lx, ly)),
            serial: SERIAL_COUNTER.next_serial(),
            time: InputTime::from_millis(time_ms),
        },
    );
    state.mark_scene_dirty();
}

fn handle_touch_motion(state: &mut CompositorState, slot: usize, lx: f64, ly: f64, time_ms: u32) {
    let Some(&touch_slot) = state.seat.touch_slots.get(&slot) else {
        return;
    };
    if state.clipboard.update_touch_dnd_pos(touch_slot, lx, ly) {
        state.mark_scene_dirty();
    }
    let focus = layout::hit_test_surface(state, lx, ly)
        .map(|(s, (ox, oy))| (s, Point::from((f64::from(ox), f64::from(oy)))));
    let touch = state.seat.touch.clone();
    touch.motion(
        state,
        focus,
        &TouchMotionEvent {
            slot: touch_slot,
            location: Point::from((lx, ly)),
            time: InputTime::from_millis(time_ms),
        },
    );
}

fn handle_touch_up(state: &mut CompositorState, slot: usize, time_ms: u32) {
    let Some(touch_slot) = state.seat.touch_slots.remove(&slot) else {
        return;
    };
    let touch = state.seat.touch.clone();
    touch.up(
        state,
        &UpEvent {
            slot: touch_slot,
            serial: SERIAL_COUNTER.next_serial(),
            time: InputTime::from_millis(time_ms),
        },
    );
}

fn handle_touch_cancel(state: &mut CompositorState) {
    grab::cancel_wm_grab(state);
    state.seat.touch_slots.clear();
    let touch = state.seat.touch.clone();
    touch.cancel(state);
}

pub use super::seat_ext::{on_surface_destroyed, on_surface_unmapped, on_toplevel_minimized};

pub fn set_keyboard_focus(state: &mut CompositorState, next: Option<WlSurface>) {
    let keyboard = state.seat.keyboard.clone();
    keyboard.set_focus(state, next, SERIAL_COUNTER.next_serial());
}

impl SeatHandler for CompositorState {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat.seat_state
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        let client = focused.and_then(|s| self.dh.get_client(s.id()).ok());
        set_data_device_focus(&self.dh, seat, client.clone());
        set_primary_focus(&self.dh, seat, client);
        on_focus_changed_constraints(self, focused);
        self.seat.ime_active = false;
        self.seat.ime_cursor_rect = IRect::default();
        sync_ime_report(self);
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        self.seat.cursor_status = image;
        self.mark_scene_dirty();
    }
}

impl TabletSeatHandler for CompositorState {
    type ToolFocus = WlSurface;
}
