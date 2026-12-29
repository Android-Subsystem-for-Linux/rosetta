//! Companion mode, pinch-Ctrl scoping, captured touchpad, stylus/graphics-tablet routing,
//! motion-range registration, and per-device geometry helpers for `InputEngine`.

use crate::engine::InputEngine;
use crate::evdev::{DEV_KEYBOARD, EV_KEY, EvdevBatch, KEY_LEFTCTRL, encode_geometry_packet};
use crate::stylus::StylusPalmSignal;
use crate::types::{
    CapturedTouchpadSample, InputDevice, MotionAxis, PacketSink, StylusIndicator, StylusSample,
    StylusTool, TabletActiveArea, TabletConfig, UiEventSink,
};

impl InputEngine {
    pub fn set_companion_mode(
        &mut self,
        enabled: bool,
        now_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        if self.companion_mode == enabled {
            return;
        }
        self.edge_guard.reset();
        self.palm_guard.reset();
        self.release_pinch_ctrl(now_ms, packets);
        self.pointer.release_active(now_ms, packets, ui);
        self.multitouch.cancel_all(now_ms, packets, ui);
        self.stylus.leave_proximity_if_active(now_ms, packets, ui);
        if !enabled {
            self.stylus
                .set_express_mmb_armed(false, now_ms, packets, ui);
        }
        self.companion_mode = enabled;
        self.pointer.set_companion_mode(enabled, ui);
        if enabled {
            self.last_touch_anchor = None;
            self.ime_fallback_anchor_y = None;
            self.viewport.reset_all(None, ui);
        }
        self.stylus
            .refresh_active_area(&self.viewport, self.companion_mode, ui);
    }

    pub fn set_tablet_config(
        &mut self,
        config: TabletConfig,
        now_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        if self.companion_mode && config.mode == crate::types::TabletMode::PenOnly {
            self.edge_guard.reset();
            self.palm_guard.reset();
            self.release_pinch_ctrl(now_ms, packets);
            self.pointer.release_active(now_ms, packets, ui);
            self.multitouch.cancel_all(now_ms, packets, ui);
        }
        self.stylus.set_tablet_config(
            config,
            &self.viewport,
            self.companion_mode,
            now_ms,
            packets,
            ui,
        );
    }

    pub fn set_external_display_size(&mut self, width: i32, height: i32, ui: &mut dyn UiEventSink) {
        self.stylus.set_external_display_size(
            width,
            height,
            &self.viewport,
            self.companion_mode,
            ui,
        );
    }

    pub fn tablet_active_area(&self) -> TabletActiveArea {
        self.stylus.tablet_active_area()
    }

    pub fn stylus_indicator(&self) -> StylusIndicator {
        self.stylus.stylus_indicator()
    }

    pub fn set_express_mmb_armed(
        &mut self,
        armed: bool,
        now_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        self.stylus
            .set_express_mmb_armed(armed, now_ms, packets, ui);
    }

    pub fn is_express_mmb_armed(&self) -> bool {
        self.stylus.is_express_mmb_armed()
    }

    pub fn on_pencil_double_click(
        &mut self,
        now_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) -> StylusTool {
        self.stylus.on_pencil_double_click(now_ms, packets, ui)
    }

    pub fn set_pointer_capture_active(
        &mut self,
        active: bool,
        now_ms: i64,
        packets: &mut dyn PacketSink,
    ) {
        if self.pointer_capture_active == active {
            return;
        }
        self.pointer_capture_active = active;
        if !active {
            self.captured_touchpad.release_all(now_ms, packets);
        }
    }

    pub fn register_motion_range(
        &mut self,
        device_id: i32,
        axis: MotionAxis,
        min: f32,
        max: f32,
        resolution: f32,
    ) {
        match axis {
            MotionAxis::X | MotionAxis::Y => {
                self.captured_touchpad
                    .register_range(device_id, axis, min, max, resolution);
            }
            MotionAxis::Distance => {
                self.stylus.register_distance_range(device_id, min, max);
            }
        }
    }

    pub fn send_geometry(
        &self,
        device: InputDevice,
        width_mm: i32,
        height_mm: i32,
        packets: &mut dyn PacketSink,
    ) {
        if width_mm <= 0 || height_mm <= 0 {
            return;
        }
        let pkt = encode_geometry_packet(device.to_dev_idx(), width_mm as u32, height_mm as u32);
        packets.send_packet(&pkt);
    }

    pub fn process_captured_touchpad(
        &mut self,
        sample: CapturedTouchpadSample<'_>,
        packets: &mut dyn PacketSink,
    ) {
        let scroll = self.captured_touchpad.process(
            sample,
            self.pointer.sensitivity,
            self.pointer.natural_scroll,
            packets,
        );
        if let Some((dv, dh)) = scroll {
            self.emit_wheel(dv, dh, sample.time_ms, packets);
        }
    }

    /// Processes a stylus event completely bypassing `EdgeGuard` and synchronizing `StylusPalmGuard`.
    pub fn process_stylus(
        &mut self,
        sample: StylusSample,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        let signal = self.stylus.process(
            sample,
            &self.viewport,
            self.companion_mode,
            self.pointer.sensitivity,
            packets,
            ui,
        );
        match signal {
            StylusPalmSignal::Active => {
                self.palm_guard.on_stylus_active();
                self.edge_guard.reset();
                self.release_pinch_ctrl(sample.time_ms, packets);
                self.pointer.release_active(sample.time_ms, packets, ui);
                self.multitouch.cancel_all(sample.time_ms, packets, ui);
            }
            StylusPalmSignal::Inactive => {
                self.palm_guard.on_stylus_inactive(sample.time_ms);
            }
            StylusPalmSignal::None => {}
        }
    }

    pub(super) fn acquire_pinch_ctrl(&mut self, ts: i64, packets: &mut dyn PacketSink) {
        if self.pinch_ctrl_held || self.pressed_keys.contains(&KEY_LEFTCTRL) {
            return;
        }
        self.pinch_ctrl_held = true;
        let mut kbd = EvdevBatch::new(DEV_KEYBOARD, 2);
        kbd.add(EV_KEY, KEY_LEFTCTRL, 1, ts).syn(ts);
        kbd.flush(packets);
    }

    pub(super) fn release_pinch_ctrl(&mut self, ts: i64, packets: &mut dyn PacketSink) {
        if !self.pinch_ctrl_held {
            return;
        }
        self.pinch_ctrl_held = false;
        if !self.pressed_keys.contains(&KEY_LEFTCTRL) {
            let mut kbd = EvdevBatch::new(DEV_KEYBOARD, 2);
            kbd.add(EV_KEY, KEY_LEFTCTRL, 0, ts).syn(ts);
            kbd.flush(packets);
        }
    }
}
