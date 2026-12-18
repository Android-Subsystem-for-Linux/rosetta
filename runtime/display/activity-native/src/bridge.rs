//! UniFFI control bridge (`DisplayActivityBridge`) exposed to `:app` Compose UI.

use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};

use crate::android_runtime::{ActivityCmd, DISPLAY_ACTIVE, EventQueue, RuntimeState, monotonic_ms};
use crate::engine::ImeViewportInput;
use crate::types::{ActivityUiEvent, SafeInsets, TouchMode};

/// Control handle for configuring `libasl.display.activity.so` and collecting low-frequency UI events.
#[derive(uniffi::Object)]
pub struct DisplayActivityBridge {
    queue: Arc<EventQueue>,
}

impl Drop for DisplayActivityBridge {
    fn drop(&mut self) {
        self.queue.close();
    }
}

#[uniffi::export]
impl DisplayActivityBridge {
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        let queue = Arc::new(EventQueue::new());
        let state = RuntimeState::global();
        {
            let mut guard = state.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(prev) = guard.ui_queue.replace(Arc::clone(&queue)) {
                prev.close();
            }
        }
        state.post_cmd(ActivityCmd::RefreshInsets);
        Arc::new(Self { queue })
    }

    pub fn set_display_active(&self, active: bool) {
        DISPLAY_ACTIVE.store(active, Ordering::Release);
        if !active {
            let now = monotonic_ms();
            RuntimeState::global().with_engine(|engine, pkts, ui| {
                engine.release_all(now, pkts, ui);
                engine.reset_session_viewport(ui);
            });
            RuntimeState::global().post_cmd(ActivityCmd::HideSoftKeyboard);
        } else {
            RuntimeState::global().post_cmd(ActivityCmd::RefreshInsets);
        }
    }

    pub fn attach_input_channel(&self, raw_fd: i32) {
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

    pub fn set_view_metrics(&self, width: i32, height: i32, density: f32) {
        RuntimeState::global().with_engine(|engine, _, _| {
            engine.set_view_metrics(width, height, density);
        });
    }

    pub fn set_touch_mode(&self, mode: TouchMode) {
        let now = monotonic_ms();
        RuntimeState::global().with_engine(|engine, pkts, ui| {
            engine.set_touch_mode(mode, now, pkts, ui);
        });
    }

    pub fn set_sensitivity(&self, sensitivity: f32) {
        RuntimeState::global().with_engine(|engine, _, _| engine.set_sensitivity(sensitivity));
    }

    pub fn set_natural_scroll(&self, enabled: bool) {
        RuntimeState::global().with_engine(|engine, _, _| engine.set_natural_scroll(enabled));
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

    pub fn update_ime_viewport(
        &self,
        occluded_bottom_px: i32,
        cutout_top_px: i32,
        has_cursor_rect: bool,
        cursor_top: f32,
        cursor_bottom: f32,
        insets_reserved: bool,
    ) {
        let input = ImeViewportInput {
            occluded_bottom_px,
            cutout_top_px,
            has_cursor_rect,
            cursor_top,
            cursor_bottom,
            insets_reserved,
        };
        RuntimeState::global().with_engine(|engine, _, ui| {
            engine.update_ime_viewport(input, ui);
        });
    }

    pub fn send_scroll(&self, delta_v_hi_res: i32, delta_h_hi_res: i32) {
        let now = monotonic_ms();
        RuntimeState::global().with_engine(|engine, pkts, _| {
            engine.send_scroll(delta_v_hi_res, delta_h_hi_res, now, pkts);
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

    pub fn send_key_tap(&self, evdev_code: i32) {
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

    pub fn send_ascii_text(&self, text: &str) {
        let now = monotonic_ms();
        RuntimeState::global().with_engine(|engine, pkts, ui| {
            engine.send_ascii_text(text, now, pkts, ui);
        });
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
        RuntimeState::global().with_engine(|engine, pkts, ui| {
            engine.release_all(now, pkts, ui);
        });
    }

    pub fn current_safe_insets(&self) -> SafeInsets {
        RuntimeState::global()
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .last_safe_insets
    }

    pub fn wait_next_event(&self) -> Option<ActivityUiEvent> {
        self.queue.wait_next()
    }

    pub fn close_event_stream(&self) {
        self.queue.close();
    }
}
