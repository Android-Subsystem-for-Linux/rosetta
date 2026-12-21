//! UniFFI control handle (`DisplayInputClient`) exposed to `runtime/display/kotlin/client`.

use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::android_runtime::{
    ActivityCmd, DISPLAY_ACTIVE, EventQueue, MutexUnpoisonExt, RuntimeState, monotonic_ms,
};
use crate::types::{DisplayInputEvent, ImeViewport, SafeInsets, TouchMode};

/// Control handle for configuring `libasl.display.client.so` and collecting low-frequency UI events.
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

impl DisplayInputClient {
    fn is_active_instance(&self) -> bool {
        RuntimeState::global().is_active_client(self.token)
    }
}

#[uniffi::export]
impl DisplayInputClient {
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        let queue = Arc::new(EventQueue::new());
        let state = RuntimeState::global();
        let token = state.claim_client_session(Arc::clone(&queue));
        state.post_cmd(ActivityCmd::RefreshInsets);
        Arc::new(Self { token, queue })
    }

    pub fn set_display_active(&self, active: bool) {
        if !self.is_active_instance() {
            return;
        }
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

    pub fn attach_input_channel_fd(&self, raw_fd: i32) {
        if raw_fd < 0 {
            return;
        }
        // SAFETY: Caller transfers exclusive ownership of the detached `ParcelFileDescriptor` fd.
        let owned = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        if !self.is_active_instance() {
            return;
        }
        RuntimeState::global().attach_input_channel(owned);
    }

    pub fn detach_input_channel(&self) {
        if !self.is_active_instance() {
            return;
        }
        RuntimeState::global().detach_input_channel(monotonic_ms());
    }

    pub fn set_view_metrics(&self, width: i32, height: i32, density: f32) {
        if !self.is_active_instance() {
            return;
        }
        RuntimeState::global().with_engine(|engine, _, _| {
            engine.set_view_metrics(width, height, density);
        });
    }

    pub fn set_touch_mode(&self, mode: TouchMode) {
        if !self.is_active_instance() {
            return;
        }
        let now = monotonic_ms();
        RuntimeState::global().with_engine(|engine, pkts, ui| {
            engine.set_touch_mode(mode, now, pkts, ui);
        });
    }

    pub fn set_sensitivity(&self, sensitivity: f32) {
        if !self.is_active_instance() {
            return;
        }
        RuntimeState::global().with_engine(|engine, _, _| engine.set_sensitivity(sensitivity));
    }

    pub fn set_natural_scroll(&self, enabled: bool) {
        if !self.is_active_instance() {
            return;
        }
        RuntimeState::global().with_engine(|engine, _, _| engine.set_natural_scroll(enabled));
    }

    pub fn set_multitouch_long_press(&self, enabled: bool) {
        if !self.is_active_instance() {
            return;
        }
        RuntimeState::global()
            .with_engine(|engine, _, ui| engine.set_multitouch_long_press(enabled, ui));
    }

    pub fn set_one_shot_right_click(&self, armed: bool) {
        if !self.is_active_instance() {
            return;
        }
        RuntimeState::global()
            .with_engine(|engine, _, ui| engine.set_one_shot_right_click(armed, ui));
    }

    pub fn set_viewport_zoom(&self, zoom: f32) {
        if !self.is_active_instance() {
            return;
        }
        RuntimeState::global().with_engine(|engine, _, ui| engine.set_viewport_zoom(zoom, ui));
    }

    pub fn reset_viewport(&self) {
        if !self.is_active_instance() {
            return;
        }
        RuntimeState::global().with_engine(|engine, _, ui| engine.reset_viewport(ui));
    }

    pub fn update_ime_viewport(&self, viewport: ImeViewport) {
        if !self.is_active_instance() {
            return;
        }
        RuntimeState::global().with_engine(|engine, _, ui| {
            engine.update_ime_viewport(viewport, ui);
        });
    }

    pub fn scroll(&self, vertical_hi_res: i32, horizontal_hi_res: i32) {
        if !self.is_active_instance() {
            return;
        }
        let now = monotonic_ms();
        RuntimeState::global().with_engine(|engine, pkts, _| {
            engine.send_scroll(vertical_hi_res, horizontal_hi_res, now, pkts);
        });
    }

    pub fn set_virtual_mouse_button(&self, evdev_button: i32, pressed: bool) {
        if !self.is_active_instance() {
            return;
        }
        if let Ok(btn) = u16::try_from(evdev_button) {
            let now = monotonic_ms();
            RuntimeState::global().with_engine(|engine, pkts, ui| {
                engine.set_virtual_mouse_button(btn, pressed, now, pkts, ui);
            });
        }
    }

    pub fn set_drag_lock(&self, locked: bool) {
        if !self.is_active_instance() {
            return;
        }
        let now = monotonic_ms();
        RuntimeState::global().with_engine(|engine, pkts, ui| {
            engine.set_drag_lock(locked, now, pkts, ui);
        });
    }

    pub fn toggle_drag_lock(&self) -> bool {
        if !self.is_active_instance() {
            return false;
        }
        let now = monotonic_ms();
        RuntimeState::global()
            .with_engine(|engine, pkts, ui| engine.toggle_drag_lock(now, pkts, ui))
    }

    pub fn tap_key(&self, evdev_code: i32) {
        if !self.is_active_instance() {
            return;
        }
        if let Ok(code) = u16::try_from(evdev_code) {
            let now = monotonic_ms();
            RuntimeState::global().with_engine(|engine, pkts, ui| {
                engine.send_key_tap(code, now, pkts, ui);
            });
        }
    }

    pub fn send_key_combo(&self, evdev_codes: Vec<i32>) {
        if !self.is_active_instance() {
            return;
        }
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
        if !self.is_active_instance() {
            return false;
        }
        let Ok(code) = u16::try_from(evdev_code) else {
            return false;
        };
        let now = monotonic_ms();
        RuntimeState::global()
            .with_engine(|engine, pkts, ui| engine.toggle_sticky_modifier(code, now, pkts, ui))
    }

    pub fn set_guest_ime_state(&self, active: bool, content_purpose: i32) {
        if !self.is_active_instance() {
            return;
        }
        let updated_cfg = RuntimeState::global()
            .with_engine(|engine, _, _| engine.set_guest_ime_state(active, content_purpose));
        if let Some(cfg) = updated_cfg {
            RuntimeState::global().post_cmd(ActivityCmd::SetImeEditorInfo(cfg));
        }
    }

    pub fn show_soft_keyboard(&self) {
        if !self.is_active_instance() {
            return;
        }
        let cfg =
            RuntimeState::global().with_engine(|engine, _, _| engine.current_ime_editor_config());
        RuntimeState::global().post_cmd(ActivityCmd::ShowSoftKeyboard(cfg));
    }

    pub fn hide_soft_keyboard(&self) {
        if !self.is_active_instance() {
            return;
        }
        RuntimeState::global().post_cmd(ActivityCmd::HideSoftKeyboard);
    }

    pub fn release_all(&self) {
        if !self.is_active_instance() {
            return;
        }
        let now = monotonic_ms();
        RuntimeState::global().with_engine(|engine, pkts, ui| {
            engine.release_all(now, pkts, ui);
        });
    }

    pub fn safe_insets(&self) -> SafeInsets {
        RuntimeState::global()
            .inner
            .lock_unpoison()
            .last_safe_insets
    }

    pub fn wait_next_event(&self) -> Option<DisplayInputEvent> {
        self.queue.wait_next()
    }

    pub fn shutdown(&self) {
        if RuntimeState::global().release_client_session(self.token) {
            DISPLAY_ACTIVE.store(false, Ordering::Release);
            let now = monotonic_ms();
            RuntimeState::global().with_engine(|engine, pkts, ui| {
                engine.release_all(now, pkts, ui);
                engine.reset_session_viewport(ui);
            });
            RuntimeState::global().post_cmd(ActivityCmd::HideSoftKeyboard);
            RuntimeState::global().detach_input_channel(now);
        }
        self.queue.close();
    }
}
