//! UniFFI control handle (`DisplayInputClient`) exposed to `runtime/graphics/kotlin/client`.

use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::android_runtime::{ActivityCmd, DISPLAY_ACTIVE, EventQueue, RuntimeState, monotonic_ms};
use crate::types::{
    DisplayInputEvent, ImeViewport, InputDevice, MotionAxis, StylusIndicator, StylusTool,
    SurfaceEdges, TabletActiveArea, TabletConfig, TouchMode, TouchpadConfig,
};

/// Control handle for configuring `libasl.graphics.client.so` and collecting low-frequency UI events.
#[derive(uniffi::Object)]
pub struct DisplayInputClient {
    token: u64,
    queue: Arc<EventQueue>,
}

impl Drop for DisplayInputClient {
    fn drop(&mut self) {
        self.queue.close();
    }
}

#[uniffi::export]
impl DisplayInputClient {
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        let queue = Arc::new(EventQueue::new());
        let state = RuntimeState::global();
        let token = state.claim_session(Arc::clone(&queue));
        Arc::new(Self { token, queue })
    }

    pub fn set_display_active(&self, active: bool) {
        DISPLAY_ACTIVE.store(active, Ordering::Release);
        if !active {
            let now = monotonic_ms();
            RuntimeState::global().with_engine_waking(|engine, pkts, ui| {
                engine.release_all(now, pkts, ui);
                engine.reset_session_viewport(ui);
            });
            RuntimeState::global().post_cmd(ActivityCmd::HideSoftKeyboard);
        }
    }

    pub fn attach_input_channel_fd(&self, raw_fd: i32) {
        if raw_fd < 0 {
            return;
        }
        // SAFETY: Caller transfers exclusive ownership of the detached `ParcelFileDescriptor` fd.
        let owned = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        RuntimeState::global().attach_input_channel(owned);
    }

    pub fn detach_input_channel(&self) {
        RuntimeState::global().detach_input_channel(monotonic_ms());
    }

    /// Updates surface dimensions, logical density, and sanitized physical `(xdpi, ydpi)`.
    pub fn set_view_metrics(&self, width: i32, height: i32, density: f32, xdpi: f32, ydpi: f32) {
        RuntimeState::global().with_engine_waking(|engine, _, ui| {
            engine.set_view_metrics(width, height, density, xdpi, ydpi, ui);
        });
    }

    /// Applies surface-relative cutout and system-gesture zones derived from the Android window.
    pub fn set_surface_edges(&self, edges: SurfaceEdges) {
        RuntimeState::global().with_engine(|engine, _, _| engine.set_surface_edges(edges));
    }

    pub fn set_touch_mode(&self, mode: TouchMode) {
        let now = monotonic_ms();
        RuntimeState::global().with_engine_waking(|engine, pkts, ui| {
            engine.set_touch_mode(mode, now, pkts, ui);
        });
    }

    /// Toggles OLED touchpad / graphics-tablet companion mode for external projection.
    pub fn set_companion_mode(&self, enabled: bool) {
        let now = monotonic_ms();
        RuntimeState::global().with_engine_waking(|engine, pkts, ui| {
            engine.set_companion_mode(enabled, now, pkts, ui);
        });
    }

    pub fn set_touchpad_config(&self, config: TouchpadConfig) {
        RuntimeState::global().with_engine(|engine, _, _| engine.set_touchpad_config(config));
    }

    pub fn set_sensitivity(&self, sensitivity: f32) {
        RuntimeState::global().with_engine(|engine, _, _| engine.set_sensitivity(sensitivity));
    }

    pub fn set_natural_scroll(&self, enabled: bool) {
        RuntimeState::global().with_engine(|engine, _, _| engine.set_natural_scroll(enabled));
    }

    pub fn set_tablet_config(&self, config: TabletConfig) {
        let now = monotonic_ms();
        RuntimeState::global().with_engine_waking(|engine, pkts, ui| {
            engine.set_tablet_config(config, now, pkts, ui);
        });
    }

    pub fn set_external_display_size(&self, width: i32, height: i32) {
        RuntimeState::global().with_engine(|engine, _, ui| {
            engine.set_external_display_size(width, height, ui);
        });
    }

    pub fn tablet_active_area(&self) -> TabletActiveArea {
        RuntimeState::global().with_engine(|engine, _, _| engine.tablet_active_area())
    }

    pub fn stylus_indicator(&self) -> StylusIndicator {
        RuntimeState::global().with_engine(|engine, _, _| engine.stylus_indicator())
    }

    pub fn set_express_mmb_armed(&self, armed: bool) {
        let now = monotonic_ms();
        RuntimeState::global().with_engine_waking(|engine, pkts, ui| {
            engine.set_express_mmb_armed(armed, now, pkts, ui);
        });
    }

    /// Registers lazily queried Android `InputDevice.MotionRange` bounds for captured touchpads
    /// (`MotionAxis::X`/`Y`) and stylus hover distance (`MotionAxis::Distance`).
    pub fn register_motion_range(
        &self,
        device_id: i32,
        axis: MotionAxis,
        min: f32,
        max: f32,
        resolution: f32,
    ) {
        RuntimeState::global().with_engine(|engine, _, _| {
            engine.register_motion_range(device_id, axis, min, max, resolution);
        });
    }

    /// Handles stylus barrel double-click (toggles Pen ↔ Eraser with strict 2-frame evdev switch).
    pub fn on_pencil_double_click(&self) -> StylusTool {
        let now = monotonic_ms();
        RuntimeState::global()
            .with_engine_waking(|engine, pkts, ui| engine.on_pencil_double_click(now, pkts, ui))
    }

    pub fn set_pointer_capture_active(&self, active: bool) {
        let now = monotonic_ms();
        RuntimeState::global().with_engine_waking(|engine, pkts, _| {
            engine.set_pointer_capture_active(active, now, pkts);
        });
    }

    /// Emits a per-device physical millimeter `GeometryPacket` (`dev_idx = 0xFF`).
    pub fn send_geometry(&self, device: InputDevice, width_mm: i32, height_mm: i32) {
        RuntimeState::global().with_engine(|engine, pkts, _| {
            engine.send_geometry(device, width_mm, height_mm, pkts);
        });
    }

    pub fn set_multitouch_long_press(&self, enabled: bool) {
        RuntimeState::global()
            .with_engine(|engine, _, ui| engine.set_multitouch_long_press(enabled, ui));
    }

    pub fn set_one_shot_right_click(&self, armed: bool) {
        RuntimeState::global()
            .with_engine(|engine, _, ui| engine.set_one_shot_right_click(armed, ui));
    }

    pub fn set_viewport_zoom(&self, zoom: f32) {
        RuntimeState::global().with_engine(|engine, _, ui| engine.set_viewport_zoom(zoom, ui));
    }

    pub fn reset_viewport(&self) {
        RuntimeState::global().with_engine(|engine, _, ui| engine.reset_viewport(ui));
    }

    pub fn update_ime_viewport(&self, viewport: ImeViewport) {
        RuntimeState::global().with_engine(|engine, _, ui| {
            engine.update_ime_viewport(viewport, ui);
        });
    }

    pub fn scroll(&self, vertical_hi_res: i32, horizontal_hi_res: i32) {
        let now = monotonic_ms();
        RuntimeState::global().with_engine(|engine, pkts, _| {
            engine.send_scroll(vertical_hi_res, horizontal_hi_res, now, pkts);
        });
    }

    pub fn set_virtual_mouse_button(&self, evdev_button: i32, pressed: bool) {
        if let Ok(btn) = u16::try_from(evdev_button) {
            let now = monotonic_ms();
            RuntimeState::global().with_engine(|engine, pkts, ui| {
                engine.set_virtual_mouse_button(btn, pressed, now, pkts, ui);
            });
        }
    }

    pub fn set_drag_lock(&self, locked: bool) {
        let now = monotonic_ms();
        RuntimeState::global().with_engine(|engine, pkts, ui| {
            engine.set_drag_lock(locked, now, pkts, ui);
        });
    }

    pub fn toggle_drag_lock(&self) -> bool {
        let now = monotonic_ms();
        RuntimeState::global()
            .with_engine(|engine, pkts, ui| engine.toggle_drag_lock(now, pkts, ui))
    }

    pub fn tap_key(&self, evdev_code: i32) {
        if let Ok(code) = u16::try_from(evdev_code) {
            let now = monotonic_ms();
            RuntimeState::global().with_engine(|engine, pkts, ui| {
                engine.send_key_tap(code, now, pkts, ui);
            });
        }
    }

    pub fn send_key_combo(&self, evdev_codes: Vec<i32>) {
        let codes: Vec<u16> = evdev_codes
            .into_iter()
            .filter_map(|c| u16::try_from(c).ok())
            .collect();
        let now = monotonic_ms();
        RuntimeState::global().with_engine(|engine, pkts, _| {
            engine.send_key_combo(&codes, now, pkts);
        });
    }

    pub fn toggle_sticky_modifier(&self, evdev_code: i32) -> bool {
        let Ok(code) = u16::try_from(evdev_code) else {
            return false;
        };
        let now = monotonic_ms();
        RuntimeState::global()
            .with_engine(|engine, pkts, ui| engine.toggle_sticky_modifier(code, now, pkts, ui))
    }

    pub fn set_guest_ime_state(&self, active: bool, content_purpose: i32) {
        let updated_cfg = RuntimeState::global()
            .with_engine(|engine, _, _| engine.set_guest_ime_state(active, content_purpose));
        if let Some(cfg) = updated_cfg {
            RuntimeState::global().post_cmd(ActivityCmd::SetImeEditorInfo(cfg));
        }
    }

    pub fn show_soft_keyboard(&self) {
        let cfg =
            RuntimeState::global().with_engine(|engine, _, _| engine.current_ime_editor_config());
        RuntimeState::global().post_cmd(ActivityCmd::ShowSoftKeyboard(cfg));
    }

    pub fn hide_soft_keyboard(&self) {
        RuntimeState::global().post_cmd(ActivityCmd::HideSoftKeyboard);
    }

    pub fn release_all(&self) {
        let now = monotonic_ms();
        RuntimeState::global().with_engine_waking(|engine, pkts, ui| {
            engine.release_all(now, pkts, ui);
        });
    }

    pub fn wait_next_event(&self) -> Option<DisplayInputEvent> {
        self.queue.wait_next()
    }

    pub fn shutdown(&self) {
        if RuntimeState::global().release_session(self.token) {
            self.set_display_active(false);
            self.detach_input_channel();
        }
        self.queue.close();
    }
}
