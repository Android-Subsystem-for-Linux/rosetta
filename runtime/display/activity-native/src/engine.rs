//! Unified pure-Rust input engine combining direct multitouch, touchpad/touch-pointer gestures,
//! hardware mouse, hardware keyboard, sticky modifiers, virtual buttons, and `GameTextInput` IME.

use std::collections::BTreeSet;

use crate::evdev::{
    ABS_X, ABS_Y, BTN_EXTRA, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_SIDE, DEV_ABS_MOUSE,
    DEV_KEYBOARD, DEV_REL_MOUSE, EV_ABS, EV_KEY, EV_REL, EvdevBatch, KEY_BACKSPACE, KEY_LEFTALT,
    KEY_LEFTMETA, KEY_LEFTSHIFT, KEY_TAB, KEY_V, MAX_EVENTS_PER_PACKET, REL_HWHEEL,
    REL_HWHEEL_HI_RES, REL_WHEEL, REL_WHEEL_HI_RES, REL_X, REL_Y, WHEEL_HI_RES_STEP,
    ascii_to_evdev, key_event_to_evdev,
};
use crate::ime::{ImeEditorConfig, ImeEngine, TextInputSnapshot};
use crate::multitouch::{MultitouchEngine, ThreeFingerSwipe, Viewport};
use crate::pointer::PointerEngine;
use crate::types::{
    ActivityUiEvent, BUTTON_BACK, BUTTON_FORWARD, BUTTON_PRIMARY, BUTTON_SECONDARY,
    BUTTON_TERTIARY, GestureFeedback, KEY_ACTION_DOWN, KEY_ACTION_UP, MOTION_ACTION_BUTTON_PRESS,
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
        ui.emit_ui(ActivityUiEvent::OneShotRightClickChanged { armed });
    }

    pub fn set_view_metrics(&mut self, width: i32, height: i32, density: f32) {
        self.viewport.width = width.max(1);
        self.viewport.height = height.max(1);
        if density > 0.0 {
            self.viewport.density = density;
        }
    }

    pub fn set_viewport_zoom(&mut self, zoom: f32, ui: &mut dyn UiEventSink) {
        self.viewport.set_zoom_centered(zoom, ui);
    }

    pub fn reset_viewport(&mut self, ui: &mut dyn UiEventSink) {
        self.viewport.update(1.0, 0.0, 0.0, ui);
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
        let swipe = match self.touch_mode {
            TouchMode::Multitouch => self.multitouch.process(
                sample,
                &self.viewport,
                &mut self.one_shot_right_click,
                packets,
                ui,
            ),
            TouchMode::Touchpad | TouchMode::TouchPointer => {
                let outcome = self.pointer.process(
                    self.touch_mode,
                    sample,
                    &mut self.viewport,
                    &mut self.one_shot_right_click,
                    packets,
                    ui,
                );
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

    #[expect(
        clippy::too_many_arguments,
        reason = "Direct port of Android KeyEvent fields plus sinks"
    )]
    pub fn process_key(
        &mut self,
        action: i32,
        scan_code: i32,
        key_code: i32,
        repeat_count: i32,
        time_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) -> bool {
        let code = key_event_to_evdev(scan_code, key_code);
        if code == 0 {
            return false;
        }
        if action != KEY_ACTION_DOWN && action != KEY_ACTION_UP {
            return false;
        }
        if action == KEY_ACTION_DOWN && repeat_count > 0 {
            return true;
        }
        let mut batch = EvdevBatch::new(DEV_KEYBOARD, 8);
        if action == KEY_ACTION_DOWN {
            self.pressed_keys.insert(code);
            batch.add(EV_KEY, code, 1, time_ms).syn(time_ms);
            if !self.sticky_modifiers.contains(&code) && !self.sticky_modifiers.is_empty() {
                self.release_sticky_modifiers(&mut batch, time_ms, ui);
            }
        } else {
            self.pressed_keys.remove(&code);
            batch.add(EV_KEY, code, 0, time_ms).syn(time_ms);
        }
        batch.flush(packets);
        true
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
                ui.emit_ui(ActivityUiEvent::DragLockChanged { locked: false });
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
            ui.emit_ui(ActivityUiEvent::GestureFeedback {
                feedback: GestureFeedback::DragLockOn,
            });
        } else {
            if self.virtual_buttons.remove(&BTN_LEFT) {
                batch.add(EV_KEY, BTN_LEFT, 0, now_ms).syn(now_ms);
            }
            ui.emit_ui(ActivityUiEvent::GestureFeedback {
                feedback: GestureFeedback::DragLockOff,
            });
        }
        ui.emit_ui(ActivityUiEvent::DragLockChanged { locked });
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

    pub fn send_key_tap(
        &mut self,
        code: u16,
        now_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        if code == 0 {
            return;
        }
        let mut batch = EvdevBatch::new(DEV_KEYBOARD, 8);
        batch.add(EV_KEY, code, 1, now_ms).syn(now_ms);
        batch.add(EV_KEY, code, 0, now_ms).syn(now_ms);
        if !self.sticky_modifiers.contains(&code) && !self.sticky_modifiers.is_empty() {
            self.release_sticky_modifiers(&mut batch, now_ms, ui);
        }
        batch.flush(packets);
    }

    pub fn send_key_combo(&mut self, codes: &[u16], now_ms: i64, packets: &mut dyn PacketSink) {
        if codes.is_empty() {
            return;
        }
        let mut batch = EvdevBatch::new(DEV_KEYBOARD, codes.len() * 4);
        for &code in codes {
            if code != 0 {
                batch.add(EV_KEY, code, 1, now_ms).syn(now_ms);
            }
        }
        for &code in codes.iter().rev() {
            if code != 0 {
                batch.add(EV_KEY, code, 0, now_ms).syn(now_ms);
            }
        }
        batch.flush(packets);
    }

    pub fn toggle_sticky_modifier(
        &mut self,
        code: u16,
        now_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) -> bool {
        let mut batch = EvdevBatch::new(DEV_KEYBOARD, 2);
        let active = if self.sticky_modifiers.remove(&code) {
            self.pressed_keys.remove(&code);
            batch.add(EV_KEY, code, 0, now_ms).syn(now_ms);
            false
        } else {
            self.sticky_modifiers.insert(code);
            self.pressed_keys.insert(code);
            batch.add(EV_KEY, code, 1, now_ms).syn(now_ms);
            true
        };
        batch.flush(packets);
        self.emit_sticky_ui(ui);
        active
    }

    pub fn send_ascii_text(
        &mut self,
        text: &str,
        now_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        let mut batch = EvdevBatch::new(DEV_KEYBOARD, 32);
        for ch in text.chars() {
            let Some((code, shift)) = ascii_to_evdev(ch) else {
                continue;
            };
            if batch.event_count() + self.sticky_modifiers.len() + 10 > MAX_EVENTS_PER_PACKET {
                batch.flush(packets);
            }
            let need_shift = shift && !self.sticky_modifiers.contains(&KEY_LEFTSHIFT);
            if need_shift {
                batch.add(EV_KEY, KEY_LEFTSHIFT, 1, now_ms).syn(now_ms);
            }
            batch.add(EV_KEY, code, 1, now_ms).syn(now_ms);
            batch.add(EV_KEY, code, 0, now_ms).syn(now_ms);
            if need_shift {
                batch.add(EV_KEY, KEY_LEFTSHIFT, 0, now_ms).syn(now_ms);
            }
            if !self.sticky_modifiers.is_empty() {
                self.release_sticky_modifiers(&mut batch, now_ms, ui);
            }
        }
        batch.flush(packets);
    }

    pub fn set_guest_ime_state(
        &mut self,
        active: bool,
        content_purpose: i32,
    ) -> Option<ImeEditorConfig> {
        if self.ime.set_guest_state(active, content_purpose) {
            Some(ImeEngine::editor_config(content_purpose))
        } else {
            None
        }
    }

    pub fn current_ime_editor_config(&self) -> ImeEditorConfig {
        ImeEngine::editor_config(self.ime.content_purpose())
    }

    pub fn mark_ime_reset_to_sentinel(&mut self) {
        self.ime.mark_reset_to_sentinel();
    }

    pub fn process_ime_snapshot(
        &mut self,
        snap: &TextInputSnapshot,
        now_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) -> bool {
        let actions = self.ime.process_state(snap, self.has_sticky_modifiers());
        for pkt in &actions.ime_packets {
            packets.send_packet(pkt);
        }
        for _ in 0..actions.backspace_count {
            self.send_key_tap(KEY_BACKSPACE, now_ms, packets, ui);
        }
        for text in &actions.ascii_fallback {
            self.send_ascii_text(text, now_ms, packets, ui);
        }
        actions.reset_to_sentinel
    }

    pub fn clear_ime_preedit(&mut self, packets: &mut dyn PacketSink) {
        if let Some(pkt) = self.ime.clear_preedit_packet() {
            packets.send_packet(&pkt);
        }
    }

    pub fn release_all(
        &mut self,
        now_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        if !self.pressed_keys.is_empty() || !self.sticky_modifiers.is_empty() {
            let mut kbd = EvdevBatch::new(DEV_KEYBOARD, self.pressed_keys.len() + 2);
            for &code in &self.pressed_keys {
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
            rel.add(EV_KEY, btn, 0, now_ms);
        }
        self.virtual_buttons.clear();
        if self.pointer.virtual_drag_locked {
            self.pointer.virtual_drag_locked = false;
            ui.emit_ui(ActivityUiEvent::DragLockChanged { locked: false });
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
            ui.emit_ui(ActivityUiEvent::OneShotRightClickChanged { armed: false });
        }
        self.pointer.release_active(now_ms, packets, ui);
        self.multitouch.cancel_all(now_ms, packets, ui);
        self.clear_ime_preedit(packets);
        self.wheel_rem_v = 0;
        self.wheel_rem_h = 0;
    }

    fn dispatch_three_finger_swipe(
        &mut self,
        swipe: ThreeFingerSwipe,
        now_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        match swipe {
            ThreeFingerSwipe::Overview => self.send_key_tap(KEY_LEFTMETA, now_ms, packets, ui),
            ThreeFingerSwipe::NotificationPanel => {
                self.send_key_combo(&[KEY_LEFTMETA, KEY_V], now_ms, packets);
            }
            ThreeFingerSwipe::NextWindow => {
                self.send_key_combo(&[KEY_LEFTALT, KEY_TAB], now_ms, packets);
            }
            ThreeFingerSwipe::PrevWindow => {
                self.send_key_combo(&[KEY_LEFTALT, KEY_LEFTSHIFT, KEY_TAB], now_ms, packets);
            }
        }
        ui.emit_ui(ActivityUiEvent::GestureFeedback {
            feedback: GestureFeedback::ThreeFingerAction,
        });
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

    fn release_sticky_modifiers(
        &mut self,
        batch: &mut EvdevBatch,
        ts: i64,
        ui: &mut dyn UiEventSink,
    ) {
        for &code in &self.sticky_modifiers {
            self.pressed_keys.remove(&code);
            batch.add(EV_KEY, code, 0, ts);
        }
        self.sticky_modifiers.clear();
        batch.syn(ts);
        self.emit_sticky_ui(ui);
    }

    fn emit_sticky_ui(&self, ui: &mut dyn UiEventSink) {
        let codes = self
            .sticky_modifiers
            .iter()
            .map(|&c| i32::from(c))
            .collect();
        ui.emit_ui(ActivityUiEvent::StickyModifiersChanged { codes });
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
