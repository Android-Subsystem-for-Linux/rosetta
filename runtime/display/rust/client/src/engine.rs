//! Unified pure-Rust input engine combining direct multitouch, touchpad/touch-pointer gestures,
//! hardware mouse, hardware keyboard, sticky modifiers, virtual buttons, and `GameTextInput` IME.

mod keyboard;

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use crate::evdev::{
    ABS_X, ABS_Y, BTN_EXTRA, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_SIDE, DEV_ABS_MOUSE,
    DEV_KEYBOARD, DEV_REL_MOUSE, EV_ABS, EV_KEY, EV_REL, EvdevBatch, MAX_EVENTS_PER_PACKET,
    REL_HWHEEL, REL_HWHEEL_HI_RES, REL_WHEEL, REL_WHEEL_HI_RES, REL_X, REL_Y, WHEEL_HI_RES_STEP,
};
use crate::gesture::{MAX_VIEWPORT_ZOOM, Viewport, ZOOM_ACTIVE_EPS};
use crate::ime::ImeEngine;
use crate::multitouch::MultitouchEngine;
use crate::pointer::PointerEngine;
use crate::types::{
    BUTTON_BACK, BUTTON_FORWARD, BUTTON_PRIMARY, BUTTON_SECONDARY, BUTTON_TERTIARY,
    DisplayInputEvent, GestureFeedback, ImeViewport, MOTION_ACTION_BUTTON_PRESS,
    MOTION_ACTION_BUTTON_RELEASE, MOTION_ACTION_CANCEL, MOTION_ACTION_DOWN,
    MOTION_ACTION_HOVER_ENTER, MOTION_ACTION_HOVER_MOVE, MOTION_ACTION_MOVE, MOTION_ACTION_SCROLL,
    MOTION_ACTION_UP, MotionSample, PacketSink, PointerMotionEvent, TouchMode, UiEventSink,
};

const MOUSE_BUTTON_MAP: [(i32, u16); 5] = [
    (BUTTON_PRIMARY, BTN_LEFT),
    (BUTTON_SECONDARY, BTN_RIGHT),
    (BUTTON_TERTIARY, BTN_MIDDLE),
    (BUTTON_BACK, BTN_SIDE),
    (BUTTON_FORWARD, BTN_EXTRA),
];

const FALLBACK_TOUCH_MAX_AGE: Duration = Duration::from_secs(5);

pub struct InputEngine {
    touch_mode: TouchMode,
    one_shot_right_click: bool,
    viewport: Viewport,
    multitouch: MultitouchEngine,
    pointer: PointerEngine,
    ime: ImeEngine,
    pressed_keys: BTreeSet<u16>,
    sticky_modifiers: BTreeSet<u16>,
    virtual_buttons: BTreeSet<u16>,
    last_rel_mouse_buttons: i32,
    last_abs_mouse_buttons: i32,
    wheel_rem_v: i32,
    wheel_rem_h: i32,
    pub(super) last_touch_anchor: Option<(f32, Instant)>,
    pub(super) ime_fallback_anchor_y: Option<f32>,
    last_ime_viewport: Option<ImeViewport>,
}

impl Default for InputEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl InputEngine {
    pub fn new() -> Self {
        Self {
            touch_mode: TouchMode::Multitouch,
            one_shot_right_click: false,
            viewport: Viewport::default(),
            multitouch: MultitouchEngine::new(),
            pointer: PointerEngine::new(),
            ime: ImeEngine::new(),
            pressed_keys: BTreeSet::new(),
            sticky_modifiers: BTreeSet::new(),
            virtual_buttons: BTreeSet::new(),
            last_rel_mouse_buttons: 0,
            last_abs_mouse_buttons: 0,
            wheel_rem_v: 0,
            wheel_rem_h: 0,
            last_touch_anchor: None,
            ime_fallback_anchor_y: None,
            last_ime_viewport: None,
        }
    }

    pub fn touch_mode(&self) -> TouchMode {
        self.touch_mode
    }

    pub fn viewport(&self) -> Viewport {
        self.viewport
    }

    pub fn is_drag_locked(&self) -> bool {
        self.pointer.virtual_drag_locked
    }

    pub fn has_sticky_modifiers(&self) -> bool {
        !self.sticky_modifiers.is_empty()
    }

    pub fn is_one_shot_right_click_armed(&self) -> bool {
        self.one_shot_right_click
    }

    pub fn set_touch_mode(
        &mut self,
        mode: TouchMode,
        now_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        if self.touch_mode == mode {
            return;
        }
        self.pointer.release_active(now_ms, packets, ui);
        self.multitouch.cancel_all(now_ms, packets, ui);
        self.touch_mode = mode;
    }

    pub fn set_sensitivity(&mut self, sensitivity: f32) {
        self.pointer.sensitivity = sensitivity.clamp(0.3, 3.0);
    }

    pub fn set_natural_scroll(&mut self, enabled: bool) {
        self.pointer.natural_scroll = enabled;
    }

    pub fn set_multitouch_long_press(&mut self, enabled: bool, ui: &mut dyn UiEventSink) {
        self.multitouch.set_long_press_enabled(enabled, ui);
    }

    pub fn set_one_shot_right_click(&mut self, armed: bool, ui: &mut dyn UiEventSink) {
        if self.one_shot_right_click == armed {
            return;
        }
        self.one_shot_right_click = armed;
        ui.emit_ui(DisplayInputEvent::OneShotRightClickChanged { armed });
    }

    pub fn set_view_metrics(&mut self, width: i32, height: i32, density: f32) {
        self.viewport.width = width.max(1);
        self.viewport.height = height.max(1);
        if density > 0.0 {
            self.viewport.density = density;
        }
    }

    pub fn set_viewport_zoom(&mut self, zoom: f32, ui: &mut dyn UiEventSink) {
        let target = zoom.clamp(1.0, MAX_VIEWPORT_ZOOM);
        if target <= ZOOM_ACTIVE_EPS {
            let preserve_ime = self.active_ime_lift_target();
            self.viewport.reset_all(preserve_ime, ui);
            return;
        }
        self.viewport.set_zoom_centered(target, ui);
    }

    fn active_ime_lift_target(&mut self) -> Option<(i32, i32, (f32, f32))> {
        let last = self.last_ime_viewport?;
        if last.occluded_bottom_px <= 0 || last.insets_reserved {
            return None;
        }
        let cursor_range = if let Some(cursor) = last.cursor {
            Some((cursor.top, cursor.bottom))
        } else {
            if self.ime_fallback_anchor_y.is_none() {
                self.ime_fallback_anchor_y = self.fresh_touch_anchor_y();
            }
            self.ime_fallback_anchor_y.map(|anchor_y| {
                let half_line = (14.0 * self.viewport.px_per_dp()
                    / self.viewport.height.max(1) as f32)
                    .min(0.08);
                (
                    (anchor_y - half_line).max(0.0),
                    (anchor_y + half_line).min(1.0),
                )
            })
        }?;
        Some((last.occluded_bottom_px, last.cutout_top_px, cursor_range))
    }

    pub fn reset_session_viewport(&mut self, ui: &mut dyn UiEventSink) {
        self.last_touch_anchor = None;
        self.ime_fallback_anchor_y = None;
        self.last_ime_viewport = None;
        self.viewport.reset_all(None, ui);
    }

    pub fn reset_viewport(&mut self, ui: &mut dyn UiEventSink) {
        self.last_touch_anchor = None;
        self.ime_fallback_anchor_y = None;
        // Preserve live cursor IME lift across orientation/surface resets and zoom resets so a
        // rotation race between Compose insets and SurfaceView.surfaceChanged cannot drop the
        // lifted viewport back under the keyboard.
        let preserve_ime = self.last_ime_viewport.and_then(|last| {
            let cursor = last.cursor?;
            (last.occluded_bottom_px > 0 && !last.insets_reserved).then_some((
                last.occluded_bottom_px,
                last.cutout_top_px,
                (cursor.top, cursor.bottom),
            ))
        });
        self.viewport.reset_all(preserve_ime, ui);
    }

    pub(super) fn fresh_touch_anchor_y(&self) -> Option<f32> {
        self.last_touch_anchor
            .filter(|(_, at)| at.elapsed() <= FALLBACK_TOUCH_MAX_AGE)
            .map(|(y, _)| y)
    }

    /// Updates automatic vertical IME viewport panning using either the guest's live cursor
    /// bounds (`cursor` in normalized display space) or, when unavailable and the guest compositor
    /// has not reserved its own IME insets, the recent tapped position.
    pub fn update_ime_viewport(&mut self, input: ImeViewport, ui: &mut dyn UiEventSink) {
        self.last_ime_viewport = Some(input);
        if input.occluded_bottom_px <= 0 {
            self.ime_fallback_anchor_y = None;
            self.viewport
                .update_ime_pan(0, input.cutout_top_px, None, ui);
            return;
        }
        let cursor_range = if input.insets_reserved {
            self.ime_fallback_anchor_y = None;
            None
        } else if let Some(cursor) = input.cursor {
            self.ime_fallback_anchor_y = None;
            Some((cursor.top, cursor.bottom))
        } else {
            if self.ime_fallback_anchor_y.is_none() {
                self.ime_fallback_anchor_y = self.fresh_touch_anchor_y();
            }
            self.ime_fallback_anchor_y.map(|anchor_y| {
                let half_line = (14.0 * self.viewport.px_per_dp()
                    / self.viewport.height.max(1) as f32)
                    .min(0.08);
                (
                    (anchor_y - half_line).max(0.0),
                    (anchor_y + half_line).min(1.0),
                )
            })
        };
        self.viewport.update_ime_pan(
            input.occluded_bottom_px,
            input.cutout_top_px,
            cursor_range,
            ui,
        );
    }

    pub fn next_deadline_ms(&self) -> Option<i64> {
        match (
            self.multitouch.next_deadline_ms(),
            self.pointer.next_deadline_ms(),
        ) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    pub fn on_timer(
        &mut self,
        now_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        self.multitouch
            .on_timer(now_ms, &self.viewport, packets, ui);
        self.pointer.on_timer(now_ms, &self.viewport, packets, ui);
    }

    pub fn process_touch(
        &mut self,
        sample: MotionSample<'_>,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        if sample.action == MOTION_ACTION_DOWN
            && sample.points.len() == 1
            && matches!(
                self.touch_mode,
                TouchMode::Multitouch | TouchMode::TouchPointer
            )
            && let Some(p) = sample.points.first()
        {
            self.last_touch_anchor = Some((self.viewport.norm_y_f32(p.y), Instant::now()));
        }
        let swipe = match self.touch_mode {
            TouchMode::Multitouch => self.multitouch.process(
                sample,
                &self.viewport,
                &mut self.one_shot_right_click,
                packets,
                ui,
            ),
            TouchMode::Touchpad | TouchMode::TouchPointer => {
                let prev_zoom = self.viewport.zoom;
                let outcome = self.pointer.process(
                    self.touch_mode,
                    sample,
                    &mut self.viewport,
                    &mut self.one_shot_right_click,
                    packets,
                    ui,
                );
                if prev_zoom > crate::gesture::ZOOM_ACTIVE_EPS
                    && self.viewport.zoom <= crate::gesture::ZOOM_ACTIVE_EPS
                    && let Some(last) = self.last_ime_viewport
                    && last.occluded_bottom_px > 0
                {
                    self.update_ime_viewport(last, ui);
                }
                if let Some((dv, dh)) = outcome.scroll_delta {
                    self.emit_wheel(dv, dh, sample.time_ms, packets);
                }
                outcome.three_finger_swipe
            }
        };
        if let Some(swipe) = swipe {
            self.dispatch_three_finger_swipe(swipe, sample.time_ms, packets, ui);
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
                    let rx = ev.x.round() as i32;
                    let ry = ev.y.round() as i32;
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

    pub fn release_all(
        &mut self,
        now_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        if !self.pressed_keys.is_empty() || !self.sticky_modifiers.is_empty() {
            let mut kbd = EvdevBatch::new(
                DEV_KEYBOARD,
                (self.pressed_keys.len() + 2).min(MAX_EVENTS_PER_PACKET),
            );
            for &code in &self.pressed_keys {
                if kbd.event_count() + 2 > MAX_EVENTS_PER_PACKET {
                    kbd.syn(now_ms);
                    kbd.flush(packets);
                }
                kbd.add(EV_KEY, code, 0, now_ms);
            }
            self.pressed_keys.clear();
            let had_sticky = !self.sticky_modifiers.is_empty();
            self.sticky_modifiers.clear();
            if had_sticky {
                self.emit_sticky_ui(ui);
            }
            if !kbd.is_empty() {
                kbd.syn(now_ms);
                kbd.flush(packets);
            }
        }

        let mut rel = EvdevBatch::new(DEV_REL_MOUSE, 8);
        if self.last_rel_mouse_buttons != 0 {
            emit_button_delta(&mut rel, self.last_rel_mouse_buttons, 0, now_ms);
            self.last_rel_mouse_buttons = 0;
        }
        for &btn in &self.virtual_buttons {
            if rel.event_count() + 2 > MAX_EVENTS_PER_PACKET {
                rel.syn(now_ms);
                rel.flush(packets);
            }
            rel.add(EV_KEY, btn, 0, now_ms);
        }
        self.virtual_buttons.clear();
        if self.pointer.virtual_drag_locked {
            self.pointer.virtual_drag_locked = false;
            ui.emit_ui(DisplayInputEvent::DragLockChanged { locked: false });
        }
        if !rel.is_empty() {
            rel.syn(now_ms);
            rel.flush(packets);
        }

        if self.last_abs_mouse_buttons != 0 {
            let mut abs = EvdevBatch::new(DEV_ABS_MOUSE, 8);
            emit_button_delta(&mut abs, self.last_abs_mouse_buttons, 0, now_ms);
            self.last_abs_mouse_buttons = 0;
            if !abs.is_empty() {
                abs.syn(now_ms);
                abs.flush(packets);
            }
        }

        if self.one_shot_right_click {
            self.one_shot_right_click = false;
            ui.emit_ui(DisplayInputEvent::OneShotRightClickChanged { armed: false });
        }
        self.pointer.release_active(now_ms, packets, ui);
        self.multitouch.cancel_all(now_ms, packets, ui);
        self.clear_ime_preedit(packets);
        self.wheel_rem_v = 0;
        self.wheel_rem_h = 0;
    }

    fn emit_wheel(&mut self, delta_v: i32, delta_h: i32, ts: i64, packets: &mut dyn PacketSink) {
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

fn emit_button_delta(batch: &mut EvdevBatch, prev: i32, next: i32, ts: i64) {
    for &(mask, btn) in &MOUSE_BUTTON_MAP {
        let was = (prev & mask) != 0;
        let now = (next & mask) != 0;
        if was != now {
            batch.add(EV_KEY, btn, i32::from(now), ts);
        }
    }
}
