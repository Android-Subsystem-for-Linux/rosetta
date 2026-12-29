//! Unified pure-Rust input engine combining direct multitouch, physical-mm OLED/pointer touchpad,
//! hardware/captured mouse & touchpad, stylus/external graphics tablet, palm rejection, hardware
//! keyboard, sticky modifiers, virtual buttons, and `GameTextInput` IME.

mod keyboard;
pub(crate) mod mouse;
mod stylus;

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use crate::captured_touchpad::CapturedTouchpadTracker;
use crate::edge_guard::{EdgeGuard, EdgeVerdict};
use crate::evdev::{
    DEV_ABS_MOUSE, DEV_KEYBOARD, DEV_REL_MOUSE, EV_KEY, EvdevBatch, MAX_EVENTS_PER_PACKET,
};
use crate::gesture::{MAX_VIEWPORT_ZOOM, Viewport, ZOOM_ACTIVE_EPS};
use crate::ime::ImeEngine;
use crate::multitouch::MultitouchEngine;
use crate::pointer::PointerEngine;
use crate::stylus::StylusEngine;
use crate::stylus::palm_guard::{PalmVerdict, StylusPalmGuard};
use crate::types::{
    DisplayInputEvent, EdgeInsets, ImeViewport, MOTION_ACTION_DOWN, MotionSample, PacketSink,
    SurfaceEdges, TouchMode, TouchpadConfig, UiEventSink,
};

const FALLBACK_TOUCH_MAX_AGE: Duration = Duration::from_secs(5);

pub struct InputEngine {
    touch_mode: TouchMode,
    companion_mode: bool,
    pointer_capture_active: bool,
    one_shot_right_click: bool,
    pinch_ctrl_held: bool,
    viewport: Viewport,
    cutout: EdgeInsets,
    edge_guard: EdgeGuard,
    palm_guard: StylusPalmGuard,
    multitouch: MultitouchEngine,
    pointer: PointerEngine,
    captured_touchpad: CapturedTouchpadTracker,
    stylus: StylusEngine,
    ime: ImeEngine,
    pressed_keys: BTreeSet<u16>,
    sticky_modifiers: BTreeSet<u16>,
    virtual_buttons: BTreeSet<u16>,
    last_rel_mouse_buttons: i32,
    last_abs_mouse_buttons: i32,
    rel_mouse_rem_x: f32,
    rel_mouse_rem_y: f32,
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
            companion_mode: false,
            pointer_capture_active: false,
            one_shot_right_click: false,
            pinch_ctrl_held: false,
            viewport: Viewport::default(),
            cutout: EdgeInsets::default(),
            edge_guard: EdgeGuard::new(),
            palm_guard: StylusPalmGuard::new(),
            multitouch: MultitouchEngine::new(),
            pointer: PointerEngine::new(),
            captured_touchpad: CapturedTouchpadTracker::new(),
            stylus: StylusEngine::new(),
            ime: ImeEngine::new(),
            pressed_keys: BTreeSet::new(),
            sticky_modifiers: BTreeSet::new(),
            virtual_buttons: BTreeSet::new(),
            last_rel_mouse_buttons: 0,
            last_abs_mouse_buttons: 0,
            rel_mouse_rem_x: 0.0,
            rel_mouse_rem_y: 0.0,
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

    pub fn is_companion_mode(&self) -> bool {
        self.companion_mode
    }

    pub fn is_pointer_capture_active(&self) -> bool {
        self.pointer_capture_active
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
        self.edge_guard.reset();
        self.release_pinch_ctrl(now_ms, packets);
        self.pointer.release_active(now_ms, packets, ui);
        self.multitouch.cancel_all(now_ms, packets, ui);
        self.touch_mode = mode;
    }

    pub fn set_sensitivity(&mut self, sensitivity: f32) {
        if sensitivity.is_finite() {
            self.pointer.sensitivity = sensitivity.clamp(0.3, 3.0);
        }
    }

    pub fn set_natural_scroll(&mut self, enabled: bool) {
        self.pointer.natural_scroll = enabled;
    }

    pub fn set_touchpad_config(&mut self, config: TouchpadConfig) {
        self.set_sensitivity(config.sensitivity);
        self.pointer.natural_scroll = config.natural_scroll;
        self.pointer.three_finger_middle_drag = config.three_finger_middle_drag;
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

    pub fn set_view_metrics(
        &mut self,
        width: i32,
        height: i32,
        density: f32,
        xdpi: f32,
        ydpi: f32,
        ui: &mut dyn UiEventSink,
    ) {
        self.viewport
            .set_metrics(width, height, density, xdpi, ydpi);
        self.stylus
            .refresh_active_area(&self.viewport, self.companion_mode, ui);
    }

    /// Applies the surface-relative cutout (IME lift top margin) and system-gesture zones
    /// (edge guard) derived from the current Android window insets.
    pub fn set_surface_edges(&mut self, edges: SurfaceEdges) {
        self.cutout = edges.cutout;
        self.edge_guard.set_zones(edges.gestures);
    }

    pub fn set_viewport_zoom(&mut self, zoom: f32, ui: &mut dyn UiEventSink) {
        if self.companion_mode {
            return;
        }
        let target = zoom.clamp(1.0, MAX_VIEWPORT_ZOOM);
        if target <= ZOOM_ACTIVE_EPS {
            let preserve_ime = self.active_ime_lift_target();
            self.viewport.reset_all(preserve_ime, ui);
            return;
        }
        self.viewport.set_zoom_centered(target, ui);
    }

    fn fallback_cursor_range(&mut self) -> Option<(f32, f32)> {
        if self.ime_fallback_anchor_y.is_none() {
            self.ime_fallback_anchor_y = self.fresh_touch_anchor_y();
        }
        self.ime_fallback_anchor_y.map(|anchor_y| {
            let half_line =
                (14.0 * self.viewport.px_per_dp() / self.viewport.height.max(1) as f32).min(0.08);
            (
                (anchor_y - half_line).max(0.0),
                (anchor_y + half_line).min(1.0),
            )
        })
    }

    fn active_ime_lift_target(&mut self) -> Option<(i32, i32, (f32, f32))> {
        let last = self.last_ime_viewport?;
        if last.occluded_bottom_px <= 0 || last.insets_reserved {
            return None;
        }
        let cursor_range = if let Some(cursor) = last.cursor {
            Some((cursor.top, cursor.bottom))
        } else {
            self.fallback_cursor_range()
        }?;
        Some((last.occluded_bottom_px, self.cutout.top, cursor_range))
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
        if self.companion_mode {
            self.viewport.reset_all(None, ui);
            return;
        }
        // Preserve live cursor IME lift across orientation/surface resets and zoom resets so a
        // rotation race between Compose insets and SurfaceView.surfaceChanged cannot drop the
        // lifted viewport back under the keyboard.
        let cutout_top = self.cutout.top;
        let preserve_ime = self.last_ime_viewport.and_then(|last| {
            let cursor = last.cursor?;
            (last.occluded_bottom_px > 0 && !last.insets_reserved).then_some((
                last.occluded_bottom_px,
                cutout_top,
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
        if self.companion_mode {
            return;
        }
        if input.occluded_bottom_px <= 0 {
            self.ime_fallback_anchor_y = None;
            self.viewport.update_ime_pan(0, self.cutout.top, None, ui);
            return;
        }
        let cursor_range = if input.insets_reserved {
            self.ime_fallback_anchor_y = None;
            None
        } else if let Some(cursor) = input.cursor {
            self.ime_fallback_anchor_y = None;
            Some((cursor.top, cursor.bottom))
        } else {
            self.fallback_cursor_range()
        };
        self.viewport
            .update_ime_pan(input.occluded_bottom_px, self.cutout.top, cursor_range, ui);
    }

    pub fn next_deadline_ms(&self) -> Option<i64> {
        [
            self.stylus.next_deadline_ms(),
            self.palm_guard.next_deadline_ms(),
            self.edge_guard.next_deadline_ms(),
            self.multitouch.next_deadline_ms(),
            self.pointer.next_deadline_ms(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub fn on_timer(
        &mut self,
        now_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        self.stylus.on_timer(now_ms, packets, ui);
        if let Some(held) = self.palm_guard.on_timer(now_ms) {
            for sample in &held {
                self.process_touch_after_palm_guard(sample.as_sample(), packets, ui);
            }
        }
        if let Some(held) = self.edge_guard.on_timer(now_ms) {
            for sample in &held {
                self.dispatch_touch(sample.as_sample(), packets, ui);
            }
        }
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
        if self.stylus.is_pen_only(self.companion_mode) {
            return;
        }
        match self.palm_guard.filter(sample) {
            PalmVerdict::Forward => self.process_touch_after_palm_guard(sample, packets, ui),
            PalmVerdict::Held => {}
            PalmVerdict::Release(held) => {
                for s in &held {
                    self.process_touch_after_palm_guard(s.as_sample(), packets, ui);
                }
            }
        }
    }

    fn process_touch_after_palm_guard(
        &mut self,
        sample: MotionSample<'_>,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        match self.edge_guard.filter(sample, &self.viewport) {
            EdgeVerdict::Forward => self.dispatch_touch(sample, packets, ui),
            EdgeVerdict::Held => {}
            EdgeVerdict::Release(held) => {
                for sample in &held {
                    self.dispatch_touch(sample.as_sample(), packets, ui);
                }
            }
        }
    }

    fn dispatch_touch(
        &mut self,
        sample: MotionSample<'_>,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        let effective_mode = if self.companion_mode {
            TouchMode::Touchpad
        } else {
            self.touch_mode
        };
        if sample.action == MOTION_ACTION_DOWN
            && sample.points.len() == 1
            && matches!(
                effective_mode,
                TouchMode::Multitouch | TouchMode::TouchPointer
            )
            && let Some(p) = sample.points.first()
        {
            self.last_touch_anchor = Some((self.viewport.norm_y_f32(p.y), Instant::now()));
        }
        let swipe = match effective_mode {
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
                    effective_mode,
                    sample,
                    &mut self.viewport,
                    &mut self.one_shot_right_click,
                    packets,
                    ui,
                );
                let now_zooming = self.pointer.is_companion_zooming();
                if now_zooming {
                    self.acquire_pinch_ctrl(sample.time_ms, packets);
                }
                if prev_zoom > ZOOM_ACTIVE_EPS
                    && self.viewport.zoom <= ZOOM_ACTIVE_EPS
                    && !self.companion_mode
                    && let Some(last) = self.last_ime_viewport
                    && last.occluded_bottom_px > 0
                {
                    self.update_ime_viewport(last, ui);
                }
                if let Some((dv, dh)) = outcome.scroll_delta {
                    self.emit_wheel(dv, dh, sample.time_ms, packets);
                }
                if !now_zooming {
                    self.release_pinch_ctrl(sample.time_ms, packets);
                }
                outcome.three_finger_swipe
            }
        };
        if let Some(swipe) = swipe {
            self.dispatch_three_finger_swipe(swipe, sample.time_ms, packets, ui);
        }
    }

    pub fn release_all(
        &mut self,
        now_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        self.release_pinch_ctrl(now_ms, packets);
        self.release_keys(now_ms, packets, ui);
        self.release_mouse_and_virtual_buttons(now_ms, packets, ui);
        if self.one_shot_right_click {
            self.one_shot_right_click = false;
            ui.emit_ui(DisplayInputEvent::OneShotRightClickChanged { armed: false });
        }
        self.edge_guard.reset();
        self.palm_guard.reset();
        self.stylus.release_all(now_ms, packets, ui);
        self.captured_touchpad.release_all(now_ms, packets);
        self.pointer.release_active(now_ms, packets, ui);
        self.multitouch.cancel_all(now_ms, packets, ui);
        self.clear_ime_preedit(packets);
        self.rel_mouse_rem_x = 0.0;
        self.rel_mouse_rem_y = 0.0;
        self.wheel_rem_v = 0;
        self.wheel_rem_h = 0;
    }

    fn release_keys(
        &mut self,
        now_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        if self.pressed_keys.is_empty() && self.sticky_modifiers.is_empty() {
            return;
        }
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

    fn release_mouse_and_virtual_buttons(
        &mut self,
        now_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        let mut rel = EvdevBatch::new(DEV_REL_MOUSE, 8);
        if self.last_rel_mouse_buttons != 0 {
            mouse::emit_button_delta(&mut rel, self.last_rel_mouse_buttons, 0, now_ms);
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
            mouse::emit_button_delta(&mut abs, self.last_abs_mouse_buttons, 0, now_ms);
            self.last_abs_mouse_buttons = 0;
            if !abs.is_empty() {
                abs.syn(now_ms);
                abs.flush(packets);
            }
        }
    }
}
