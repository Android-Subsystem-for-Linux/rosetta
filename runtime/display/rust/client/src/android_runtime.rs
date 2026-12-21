//! Android `GameActivity` 4.4.2 native runtime (`android_main`) and `ALooper` event loop.
//!
//! Runs on `android_native_app_glue`'s dedicated thread, polling `ALooper` with zero idle CPU,
//! draining 120 Hz historical motion samples, hardware keys, `GameTextInput` Option B IME state
//! snapshots, and display-cutout window insets, then writing evdev (`0..=3`) and IME (`0xFE`)
//! packets straight to `:employeeN`'s `InputHub` over `SOCK_SEQPACKET`.

mod input;
mod state;

use std::ffi::{c_char, c_void};
use std::ptr;
use std::sync::atomic::Ordering;

use asl_game_activity::sys;
use log::warn;

use crate::evdev::KEY_ENTER;
use crate::ime::{ImeEditorConfig, TextInputSnapshot, decode_modified_utf8};
use crate::types::{DisplayInputEvent, SafeInsets};

pub(crate) use state::{
    ActivityCmd, DISPLAY_ACTIVE, EventQueue, MutexUnpoisonExt, RuntimeState, monotonic_ms,
};

const AKEYCODE_BACK: i32 = 4;
const AKEYCODE_VOLUME_UP: i32 = 24;
const AKEYCODE_VOLUME_DOWN: i32 = 25;
const AKEYCODE_VOLUME_MUTE: i32 = 164;
const AKEYCODE_POWER: i32 = 26;
const AKEYCODE_CAMERA: i32 = 27;

fn execute_activity_cmd(activity: *mut sys::GameActivity, cmd: ActivityCmd) {
    if activity.is_null() {
        return;
    }
    match cmd {
        ActivityCmd::ShowSoftKeyboard(cfg) => {
            apply_ime_editor_info(activity, cfg);
            RuntimeState::global().with_engine(|engine, _, _| engine.mark_ime_reset_to_sentinel());
            push_sentinel_state(activity);
            // SAFETY: `activity` is live on `android_main`'s thread.
            unsafe {
                sys::GameActivity_showSoftInput(
                    activity,
                    u32::from(sys::GAMEACTIVITY_SHOW_SOFT_INPUT_IMPLICIT),
                );
            }
        }
        ActivityCmd::HideSoftKeyboard => {
            RuntimeState::global().with_engine(|engine, pkts, _| engine.clear_ime_preedit(pkts));
            // SAFETY: `activity` is live on `android_main`'s thread.
            unsafe {
                sys::GameActivity_hideSoftInput(
                    activity,
                    u32::from(sys::GAMEACTIVITY_HIDE_SOFT_INPUT_NOT_ALWAYS),
                );
            }
        }
        ActivityCmd::SetImeEditorInfo(cfg) => apply_ime_editor_info(activity, cfg),
        ActivityCmd::RefreshInsets => refresh_cutout_insets(activity),
    }
}

fn apply_ime_editor_info(activity: *mut sys::GameActivity, cfg: ImeEditorConfig) {
    // SAFETY: `activity` is live on `android_main`'s thread.
    unsafe {
        sys::GameActivity_setImeEditorInfo(
            activity,
            cfg.input_type,
            cfg.action_id,
            cfg.ime_options,
        );
    }
}

fn push_sentinel_state(activity: *mut sys::GameActivity) {
    // U+200B ZERO WIDTH SPACE: 3 bytes UTF-8, 1 UTF-16 code unit, cursor placed right after it.
    static SENTINEL_CSTR: &[u8] = b"\xE2\x80\x8B\0";
    let state = sys::GameTextInputState {
        text_UTF8: SENTINEL_CSTR.as_ptr().cast::<c_char>(),
        text_length: 3,
        selection: sys::GameTextInputSpan { start: 1, end: 1 },
        composingRegion: sys::GameTextInputSpan {
            start: sys::SPAN_UNDEFINED,
            end: sys::SPAN_UNDEFINED,
        },
    };
    // SAFETY: `activity` is live on `android_main`'s thread and `SENTINEL_CSTR` is `'static`.
    unsafe {
        sys::GameActivity_setTextInputState(activity, &state);
    }
}

fn refresh_cutout_insets(activity: *mut sys::GameActivity) {
    if activity.is_null() {
        return;
    }
    let mut cutout = sys::ARect {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: `activity` is live and `cutout` is a valid writable `ARect`.
    unsafe {
        sys::GameActivity_getWindowInsets(
            activity,
            sys::GAMECOMMON_INSETS_TYPE_DISPLAY_CUTOUT,
            &mut cutout,
        );
    }
    RuntimeState::global().update_safe_insets(SafeInsets {
        top: cutout.top.max(0),
        bottom: cutout.bottom.max(0),
        left: cutout.left.max(0),
        right: cutout.right.max(0),
    });
}

unsafe extern "C" fn motion_event_filter(_event: *const sys::GameActivityMotionEvent) -> bool {
    DISPLAY_ACTIVE.load(Ordering::Acquire)
}

unsafe extern "C" fn key_event_filter(event: *const sys::GameActivityKeyEvent) -> bool {
    if !DISPLAY_ACTIVE.load(Ordering::Acquire) || event.is_null() {
        return false;
    }
    // SAFETY: `event` is non-null and provided by `android_native_app_glue` during key dispatch.
    let ev = unsafe { &*event };
    let is_mouse =
        (ev.source & (sys::AINPUT_SOURCE_MOUSE as i32)) == (sys::AINPUT_SOURCE_MOUSE as i32);
    match ev.keyCode {
        AKEYCODE_VOLUME_UP | AKEYCODE_VOLUME_DOWN | AKEYCODE_VOLUME_MUTE | AKEYCODE_POWER
        | AKEYCODE_CAMERA => false,
        AKEYCODE_BACK => is_mouse,
        _ => true,
    }
}

unsafe extern "C" fn on_app_cmd(app: *mut sys::android_app, cmd: i32) {
    if app.is_null() {
        return;
    }
    // SAFETY: `app` is guaranteed valid during `onAppCmd` callback on `android_main`'s thread.
    let app_ref = unsafe { &*app };
    if !RuntimeState::global().is_active_looper_ptr(app_ref.looper) {
        return;
    }
    match cmd {
        x if x == i32::from(sys::APP_CMD_INIT_WINDOW)
            || x == i32::from(sys::APP_CMD_WINDOW_INSETS_CHANGED)
            || x == i32::from(sys::APP_CMD_WINDOW_RESIZED)
            || x == i32::from(sys::APP_CMD_CONFIG_CHANGED) =>
        {
            refresh_cutout_insets(app_ref.activity);
        }
        x if x == i32::from(sys::APP_CMD_SOFTWARE_KB_VIS_CHANGED) => {
            let visible = app_ref.softwareKeyboardVisible;
            RuntimeState::global().with_engine(|engine, pkts, ui| {
                if !visible {
                    engine.clear_ime_preedit(pkts);
                }
                ui.emit_ui(DisplayInputEvent::SoftKeyboardVisibilityChanged { visible });
            });
        }
        x if x == i32::from(sys::APP_CMD_EDITOR_ACTION) => {
            let now = monotonic_ms();
            RuntimeState::global().with_engine(|engine, pkts, ui| {
                engine.clear_ime_preedit(pkts);
                engine.send_key_tap(KEY_ENTER, now, pkts, ui);
            });
        }
        x if x == i32::from(sys::APP_CMD_LOST_FOCUS) || x == i32::from(sys::APP_CMD_PAUSE) => {
            let now = monotonic_ms();
            RuntimeState::global().with_engine(|engine, pkts, ui| {
                engine.release_all(now, pkts, ui);
            });
        }
        _ => {}
    }
}

unsafe extern "C" fn on_text_input_event(
    _activity: *mut sys::GameActivity,
    state: *const sys::GameTextInputState,
) {
    if state.is_null() {
        return;
    }
    // SAFETY: `state` is guaranteed valid by `GameActivity` for the duration of this callback.
    let st = unsafe { &*state };
    let text = if st.text_UTF8.is_null() || st.text_length <= 0 {
        String::new()
    } else {
        // SAFETY: `text_UTF8` points to `text_length` bytes of Modified UTF-8.
        let slice = unsafe {
            std::slice::from_raw_parts(st.text_UTF8.cast::<u8>(), st.text_length as usize)
        };
        decode_modified_utf8(slice)
    };
    RuntimeState::global().push_ime_snapshot(TextInputSnapshot {
        text,
        sel_start_u16: st.selection.start,
        sel_end_u16: st.selection.end,
        comp_start_u16: st.composingRegion.start,
        comp_end_u16: st.composingRegion.end,
    });
}

/// Entry point invoked by `android_native_app_glue` inside `libgame-activity.a`.
///
/// # Safety
/// Must only be called by `android_native_app_glue` with a valid `android_app` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn android_main(app: *mut sys::android_app) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("AslDisplayClient"),
    );
    if app.is_null() {
        warn!("android_main received null android_app");
        return;
    }

    let state = RuntimeState::global();
    // SAFETY: `app` is valid for the lifetime of `android_main`.
    let looper_token = unsafe {
        (*app).onAppCmd = Some(on_app_cmd);
        sys::GameActivityPointerAxes_enableAxis(sys::AMOTION_EVENT_AXIS_VSCROLL as i32);
        sys::GameActivityPointerAxes_enableAxis(sys::AMOTION_EVENT_AXIS_HSCROLL as i32);
        sys::android_app_set_motion_event_filter(app, Some(motion_event_filter));
        sys::android_app_set_key_event_filter(app, Some(key_event_filter));
        let token = state.claim_looper((*app).looper);
        // `android_native_app_glue`'s default `onTextInputEvent` only sets `textInputState = 1`
        // without waking `ALooper`; override it to queue every snapshot in FIFO order and wake
        // `ALooper_pollOnce(-1)` immediately with zero idle polling.
        if !(*app).activity.is_null() && !(*(*app).activity).callbacks.is_null() {
            (*(*(*app).activity).callbacks).onTextInputEvent = Some(on_text_input_event);
        }
        refresh_cutout_insets((*app).activity);
        token
    };

    loop {
        // SAFETY: `app` stays live until `destroyRequested != 0`.
        if unsafe { (*app).destroyRequested != 0 } {
            break;
        }
        let timeout_ms = state.with_engine(|engine, _, _| match engine.next_deadline_ms() {
            Some(deadline) => (deadline - monotonic_ms()).clamp(1, i32::MAX as i64) as i32,
            None => -1,
        });
        let mut events: i32 = 0;
        let mut source: *mut c_void = ptr::null_mut();
        // SAFETY: `ALooper_pollOnce` runs on `android_main`'s looper thread.
        let ident =
            unsafe { sys::ALooper_pollOnce(timeout_ms, ptr::null_mut(), &mut events, &mut source) };
        if ident == i32::from(sys::LOOPER_ID_USER) {
            state.flush_pending_packets();
        } else if ident >= 0 && !source.is_null() {
            // SAFETY: `source` is an `android_poll_source*` registered by `android_native_app_glue`.
            unsafe {
                let poll = &*source.cast::<sys::android_poll_source>();
                if let Some(process) = poll.process {
                    process(app, source.cast::<sys::android_poll_source>());
                }
            }
        }
        // SAFETY: `app` stays live until `destroyRequested != 0`.
        if unsafe { (*app).destroyRequested != 0 } {
            break;
        }
        if !state.is_active_looper(looper_token) {
            continue;
        }
        // SAFETY: `(*app).activity` is valid while `destroyRequested == 0`.
        let activity = unsafe { (*app).activity };
        for cmd in state.drain_cmds() {
            execute_activity_cmd(activity, cmd);
        }
        let now = monotonic_ms();
        state.with_engine(|engine, pkts, ui| engine.on_timer(now, pkts, ui));
        input::drain_input_buffers(app);
        input::drain_text_input(activity);
    }

    if state.clear_looper_if_matching(looper_token) {
        let now = monotonic_ms();
        state.with_engine(|engine, pkts, ui| engine.release_all(now, pkts, ui));
    }
}
