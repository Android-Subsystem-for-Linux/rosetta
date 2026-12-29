//! Hardware mouse, virtual mouse button, drag-lock, and wheel dispatch methods for `InputEngine`.

use crate::engine::InputEngine;
use crate::evdev::{
    ABS_X, ABS_Y, BTN_EXTRA, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_SIDE, DEV_ABS_MOUSE,
    DEV_REL_MOUSE, EV_ABS, EV_KEY, EV_REL, EvdevBatch, REL_HWHEEL, REL_HWHEEL_HI_RES, REL_WHEEL,
    REL_WHEEL_HI_RES, REL_X, REL_Y, WHEEL_HI_RES_STEP,
};
use crate::types::{
    BUTTON_BACK, BUTTON_FORWARD, BUTTON_PRIMARY, BUTTON_SECONDARY, BUTTON_TERTIARY,
    DisplayInputEvent, GestureFeedback, MOTION_ACTION_BUTTON_PRESS, MOTION_ACTION_BUTTON_RELEASE,
    MOTION_ACTION_CANCEL, MOTION_ACTION_DOWN, MOTION_ACTION_HOVER_ENTER, MOTION_ACTION_HOVER_MOVE,
    MOTION_ACTION_MOVE, MOTION_ACTION_SCROLL, MOTION_ACTION_UP, PacketSink, PointerMotionEvent,
    UiEventSink,
};

const MOUSE_BUTTON_MAP: [(i32, u16); 5] = [
    (BUTTON_PRIMARY, BTN_LEFT),
    (BUTTON_SECONDARY, BTN_RIGHT),
    (BUTTON_TERTIARY, BTN_MIDDLE),
    (BUTTON_BACK, BTN_SIDE),
    (BUTTON_FORWARD, BTN_EXTRA),
];

impl InputEngine {
    pub fn current_mouse_buttons(&self, relative: bool) -> i32 {
        if relative {
            self.last_rel_mouse_buttons
        } else {
            self.last_abs_mouse_buttons
        }
    }

    pub fn process_mouse(&mut self, ev: PointerMotionEvent, packets: &mut dyn PacketSink) {
        let ts = ev.time_ms;
        if ev.action == MOTION_ACTION_SCROLL {
            let v = (ev.vscroll * WHEEL_HI_RES_STEP as f32).round() as i32;
            let h = (ev.hscroll * WHEEL_HI_RES_STEP as f32).round() as i32;
            if v != 0 || h != 0 {
                self.emit_wheel(v, h, ts, packets);
            }
            return;
        }

        let dev_idx = if ev.relative {
            DEV_REL_MOUSE
        } else {
            DEV_ABS_MOUSE
        };
        let mut batch = EvdevBatch::new(dev_idx, 10);
        match ev.action {
            MOTION_ACTION_MOVE | MOTION_ACTION_HOVER_MOVE | MOTION_ACTION_HOVER_ENTER => {
                if ev.relative {
                    let dx = if ev.x.is_finite() { ev.x } else { 0.0 };
                    let dy = if ev.y.is_finite() { ev.y } else { 0.0 };
                    let tx = self.rel_mouse_rem_x + dx;
                    let ty = self.rel_mouse_rem_y + dy;
                    let rx = tx.round() as i32;
                    let ry = ty.round() as i32;
                    self.rel_mouse_rem_x = tx - rx as f32;
                    self.rel_mouse_rem_y = ty - ry as f32;
                    if rx != 0 {
                        batch.add(EV_REL, REL_X, rx, ts);
                    }
                    if ry != 0 {
                        batch.add(EV_REL, REL_Y, ry, ts);
                    }
                } else {
                    batch.add(EV_ABS, ABS_X, self.viewport.norm_x(ev.x), ts);
                    batch.add(EV_ABS, ABS_Y, self.viewport.norm_y(ev.y), ts);
                }
            }
            MOTION_ACTION_DOWN
            | MOTION_ACTION_UP
            | MOTION_ACTION_BUTTON_PRESS
            | MOTION_ACTION_BUTTON_RELEASE
                if !ev.relative =>
            {
                batch.add(EV_ABS, ABS_X, self.viewport.norm_x(ev.x), ts);
                batch.add(EV_ABS, ABS_Y, self.viewport.norm_y(ev.y), ts);
            }
            _ => {}
        }

        let next_buttons = if ev.action == MOTION_ACTION_CANCEL {
            0
        } else {
            ev.button_state
        };
        let prev_buttons = if ev.relative {
            &mut self.last_rel_mouse_buttons
        } else {
            &mut self.last_abs_mouse_buttons
        };
        if next_buttons != *prev_buttons {
            emit_button_delta(&mut batch, *prev_buttons, next_buttons, ts);
            *prev_buttons = next_buttons;
        }
        if !batch.is_empty() {
            batch.syn(ts);
            batch.flush(packets);
        }
    }

    pub fn send_scroll(
        &mut self,
        delta_v_hi_res: i32,
        delta_h_hi_res: i32,
        now_ms: i64,
        packets: &mut dyn PacketSink,
    ) {
        if delta_v_hi_res != 0 || delta_h_hi_res != 0 {
            self.emit_wheel(delta_v_hi_res, delta_h_hi_res, now_ms, packets);
        }
    }

    pub fn set_virtual_mouse_button(
        &mut self,
        evdev_button: u16,
        pressed: bool,
        now_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        let mut batch = EvdevBatch::new(DEV_REL_MOUSE, 4);
        if pressed {
            if evdev_button == BTN_LEFT && self.pointer.virtual_drag_locked {
                self.pointer.virtual_drag_locked = false;
                ui.emit_ui(DisplayInputEvent::DragLockChanged { locked: false });
            }
            if self.virtual_buttons.insert(evdev_button) {
                batch.add(EV_KEY, evdev_button, 1, now_ms).syn(now_ms);
            }
        } else if self.virtual_buttons.remove(&evdev_button) {
            batch.add(EV_KEY, evdev_button, 0, now_ms).syn(now_ms);
        }
        batch.flush(packets);
    }

    pub fn set_drag_lock(
        &mut self,
        locked: bool,
        now_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        if self.pointer.virtual_drag_locked == locked {
            return;
        }
        self.pointer.virtual_drag_locked = locked;
        let mut batch = EvdevBatch::new(DEV_REL_MOUSE, 4);
        if locked {
            if self.virtual_buttons.insert(BTN_LEFT) {
                batch.add(EV_KEY, BTN_LEFT, 1, now_ms).syn(now_ms);
            }
            ui.emit_ui(DisplayInputEvent::GestureFeedback {
                feedback: GestureFeedback::DragLockOn,
            });
        } else {
            if self.virtual_buttons.remove(&BTN_LEFT) {
                batch.add(EV_KEY, BTN_LEFT, 0, now_ms).syn(now_ms);
            }
            ui.emit_ui(DisplayInputEvent::GestureFeedback {
                feedback: GestureFeedback::DragLockOff,
            });
        }
        ui.emit_ui(DisplayInputEvent::DragLockChanged { locked });
        batch.flush(packets);
    }

    pub fn toggle_drag_lock(
        &mut self,
        now_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) -> bool {
        let next = !self.pointer.virtual_drag_locked;
        self.set_drag_lock(next, now_ms, packets, ui);
        next
    }

    pub(super) fn emit_wheel(
        &mut self,
        delta_v: i32,
        delta_h: i32,
        ts: i64,
        packets: &mut dyn PacketSink,
    ) {
        let mut batch = EvdevBatch::new(DEV_REL_MOUSE, 6);
        if delta_v != 0 {
            batch.add(EV_REL, REL_WHEEL_HI_RES, delta_v, ts);
            self.wheel_rem_v += delta_v;
            let ticks = self.wheel_rem_v / WHEEL_HI_RES_STEP;
            if ticks != 0 {
                self.wheel_rem_v -= ticks * WHEEL_HI_RES_STEP;
                batch.add(EV_REL, REL_WHEEL, ticks, ts);
            }
        }
        if delta_h != 0 {
            batch.add(EV_REL, REL_HWHEEL_HI_RES, delta_h, ts);
            self.wheel_rem_h += delta_h;
            let ticks = self.wheel_rem_h / WHEEL_HI_RES_STEP;
            if ticks != 0 {
                self.wheel_rem_h -= ticks * WHEEL_HI_RES_STEP;
                batch.add(EV_REL, REL_HWHEEL, ticks, ts);
            }
        }
        if !batch.is_empty() {
            batch.syn(ts);
            batch.flush(packets);
        }
    }
}

pub(crate) fn emit_button_delta(batch: &mut EvdevBatch, prev: i32, next: i32, ts: i64) {
    for &(mask, btn) in &MOUSE_BUTTON_MAP {
        let was = (prev & mask) != 0;
        let now = (next & mask) != 0;
        if was != now {
            batch.add(EV_KEY, btn, i32::from(now), ts);
        }
    }
}
