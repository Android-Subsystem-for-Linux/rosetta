//! Keyboard, sticky-modifier, ASCII fallback, 3-finger shortcut, and `GameTextInput` IME
//! dispatch methods for `InputEngine`.

use crate::engine::InputEngine;
use crate::evdev::{
    DEV_KEYBOARD, EV_KEY, EvdevBatch, KEY_BACKSPACE, KEY_LEFTALT, KEY_LEFTMETA, KEY_LEFTSHIFT,
    KEY_TAB, KEY_V, MAX_EVENTS_PER_PACKET, ascii_to_evdev, key_event_to_evdev,
};
use crate::gesture::ThreeFingerSwipe;
use crate::ime::{ImeEditorConfig, ImeEngine, TextInputSnapshot};
use crate::types::{
    DisplayInputEvent, GestureFeedback, KEY_ACTION_DOWN, KEY_ACTION_UP, PacketSink, UiEventSink,
};

/// Android 14+ (API 34) standard stylus tail-button keycode (`KeyEvent.KEYCODE_STYLUS_BUTTON_TAIL`).
pub const AKEYCODE_STYLUS_BUTTON_TAIL: i32 = 311;

impl InputEngine {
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
        if key_code == AKEYCODE_STYLUS_BUTTON_TAIL {
            return match action {
                KEY_ACTION_DOWN => {
                    if repeat_count == 0 {
                        self.on_pencil_double_click(time_ms, packets, ui);
                    }
                    true
                }
                KEY_ACTION_UP => true,
                _ => false,
            };
        }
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
                self.release_sticky_modifiers(&mut batch, time_ms, packets, ui);
            }
        } else {
            self.pressed_keys.remove(&code);
            batch.add(EV_KEY, code, 0, time_ms).syn(time_ms);
        }
        batch.flush(packets);
        true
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
            self.release_sticky_modifiers(&mut batch, now_ms, packets, ui);
        }
        batch.flush(packets);
    }

    pub fn send_key_combo(&mut self, codes: &[u16], now_ms: i64, packets: &mut dyn PacketSink) {
        if codes.is_empty() {
            return;
        }
        let mut batch = EvdevBatch::new(DEV_KEYBOARD, (codes.len() * 4).min(MAX_EVENTS_PER_PACKET));
        for &code in codes {
            if code != 0 {
                batch.flush_if_full(2, packets);
                batch.add(EV_KEY, code, 1, now_ms).syn(now_ms);
            }
        }
        for &code in codes.iter().rev() {
            if code != 0 {
                batch.flush_if_full(2, packets);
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
            batch.flush_if_full(8, packets);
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
                self.release_sticky_modifiers(&mut batch, now_ms, packets, ui);
            }
        }
        batch.flush(packets);
    }

    pub fn set_guest_ime_state(
        &mut self,
        active: bool,
        content_purpose: i32,
    ) -> Option<ImeEditorConfig> {
        let was_active = self.ime.is_guest_ime_active();
        if active && !was_active {
            self.ime_fallback_anchor_y = self.fresh_touch_anchor_y();
        }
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

    pub fn process_ime_snapshots(
        &mut self,
        snapshots: &[TextInputSnapshot],
        now_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) -> bool {
        let mut reset_requested = false;
        for snap in snapshots {
            if self.process_ime_snapshot(snap, now_ms, packets, ui) {
                reset_requested = true;
            }
        }
        self.ime.finalize_batch_reset(reset_requested)
    }

    pub fn clear_ime_preedit(&mut self, packets: &mut dyn PacketSink) {
        if let Some(pkt) = self.ime.clear_preedit_packet() {
            packets.send_packet(&pkt);
        }
    }

    pub(super) fn dispatch_three_finger_swipe(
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
        ui.emit_ui(DisplayInputEvent::GestureFeedback {
            feedback: GestureFeedback::ThreeFingerAction,
        });
    }

    pub(super) fn release_sticky_modifiers(
        &mut self,
        batch: &mut EvdevBatch,
        ts: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        for &code in &self.sticky_modifiers {
            self.pressed_keys.remove(&code);
            if batch.event_count() + 2 > MAX_EVENTS_PER_PACKET {
                batch.syn(ts);
                batch.flush(packets);
            }
            batch.add(EV_KEY, code, 0, ts);
        }
        self.sticky_modifiers.clear();
        batch.syn(ts);
        self.emit_sticky_ui(ui);
    }

    pub(super) fn emit_sticky_ui(&self, ui: &mut dyn UiEventSink) {
        let codes = self
            .sticky_modifiers
            .iter()
            .map(|&c| i32::from(c))
            .collect();
        ui.emit_ui(DisplayInputEvent::StickyModifiersChanged { codes });
    }
}
