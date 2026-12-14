//! Android `GameActivity` 4.4.2 native runtime (`android_main`) and shared process-wide input state.
//!
//! Runs on `android_native_app_glue`'s dedicated thread, polling `ALooper` with zero idle CPU,
//! draining 120 Hz historical motion samples, hardware keys, `GameTextInput` Option B IME state
//! snapshots, and display-cutout window insets, then writing evdev (`0..=3`) and IME (`0xFE`)
//! packets straight to `:workerN`'s `InputHub` over `SOCK_SEQPACKET`.

use std::collections::VecDeque;
use std::ffi::{c_char, c_void};
use std::os::fd::OwnedFd;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};

use log::{debug, warn};
use rustix::net::{SendFlags, send};

use crate::engine::InputEngine;
use crate::evdev::KEY_ENTER;
use crate::ime::{ImeEditorConfig, TextInputSnapshot, decode_modified_utf8};
use crate::types::{
    ActivityUiEvent, MOTION_ACTION_MOVE, MotionSample, PacketSink, PointerMotionEvent, SafeInsets,
    TouchPoint, UiEventSink,
};

#[allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code,
    clippy::all,
    reason = "bindgen-generated Jetpack GameActivity C bindings"
)]
mod sys {
    include!(concat!(env!("OUT_DIR"), "/game_activity_sys.rs"));
}

const MAX_UI_QUEUE: usize = 256;
const AKEYCODE_BACK: i32 = 4;
const AKEYCODE_VOLUME_UP: i32 = 24;
const AKEYCODE_VOLUME_DOWN: i32 = 25;
const AKEYCODE_VOLUME_MUTE: i32 = 164;
const AKEYCODE_POWER: i32 = 26;
const AKEYCODE_CAMERA: i32 = 27;

pub(crate) static DISPLAY_ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
pub(crate) enum ActivityCmd {
    ShowSoftKeyboard(ImeEditorConfig),
    HideSoftKeyboard,
    SetImeEditorInfo(ImeEditorConfig),
    RefreshInsets,
}

pub(crate) struct EventQueue {
    state: Mutex<EventQueueState>,
    cv: Condvar,
}

struct EventQueueState {
    items: VecDeque<ActivityUiEvent>,
    closed: bool,
}

impl EventQueue {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(EventQueueState {
                items: VecDeque::with_capacity(32),
                closed: false,
            }),
            cv: Condvar::new(),
        }
    }

    pub(crate) fn push(&self, ev: ActivityUiEvent) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.closed {
            return;
        }
        if guard.items.len() >= MAX_UI_QUEUE {
            guard.items.pop_front();
        }
        guard.items.push_back(ev);
        self.cv.notify_one();
    }

    pub(crate) fn wait_next(&self) -> Option<ActivityUiEvent> {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(ev) = guard.items.pop_front() {
                return Some(ev);
            }
            if guard.closed {
                return None;
            }
            guard = self.cv.wait(guard).unwrap_or_else(PoisonError::into_inner);
        }
    }

    pub(crate) fn close(&self) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.closed = true;
        self.cv.notify_all();
    }
}

struct LooperHandle(*mut sys::ALooper);

// SAFETY: `ALooper_wake` is explicitly thread-safe in the Android NDK; we clear the pointer before
// `android_main` exits so no thread ever dereferences a destroyed `ALooper`.
unsafe impl Send for LooperHandle {}

pub(crate) struct RuntimeInner {
    pub(crate) engine: InputEngine,
    pub(crate) channel_fd: Option<OwnedFd>,
    pub(crate) ui_queue: Option<Arc<EventQueue>>,
    pub(crate) last_safe_insets: SafeInsets,
}

pub(crate) struct RuntimeState {
    pub(crate) inner: Mutex<RuntimeInner>,
    looper: Mutex<Option<LooperHandle>>,
    pending_cmds: Mutex<VecDeque<ActivityCmd>>,
    pending_ime: Mutex<VecDeque<TextInputSnapshot>>,
}

impl RuntimeState {
    pub(crate) fn global() -> &'static Self {
        static INSTANCE: OnceLock<RuntimeState> = OnceLock::new();
        INSTANCE.get_or_init(|| Self {
            inner: Mutex::new(RuntimeInner {
                engine: InputEngine::new(),
                channel_fd: None,
                ui_queue: None,
                last_safe_insets: SafeInsets::default(),
            }),
            looper: Mutex::new(None),
            pending_cmds: Mutex::new(VecDeque::new()),
            pending_ime: Mutex::new(VecDeque::new()),
        })
    }

    fn set_looper(&self, looper: Option<*mut sys::ALooper>) {
        let mut guard = self.looper.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = looper.map(LooperHandle);
    }

    fn wake_looper(&self) {
        let guard = self.looper.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(handle) = guard.as_ref()
            && !handle.0.is_null()
        {
            // SAFETY: `looper` is protected by `self.looper` and cleared before `android_main`
            // exits; `ALooper_wake` is thread-safe.
            unsafe {
                sys::ALooper_wake(handle.0);
            }
        }
    }

    pub(crate) fn post_cmd(&self, cmd: ActivityCmd) {
        self.pending_cmds
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(cmd);
        self.wake_looper();
    }

    fn push_ime_snapshot(&self, snap: TextInputSnapshot) {
        self.pending_ime
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(snap);
        self.wake_looper();
    }

    fn drain_ime_snapshots(&self) -> Vec<TextInputSnapshot> {
        self.pending_ime
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
            .collect()
    }

    fn drain_cmds(&self, activity: *mut sys::GameActivity) {
        let cmds: Vec<ActivityCmd> = self
            .pending_cmds
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
            .collect();
        for cmd in cmds {
            execute_activity_cmd(activity, cmd);
        }
    }

    pub(crate) fn with_engine<R>(
        &self,
        f: impl FnOnce(&mut InputEngine, &mut dyn PacketSink, &mut dyn UiEventSink) -> R,
    ) -> R {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let RuntimeInner {
            engine,
            channel_fd,
            ui_queue,
            ..
        } = &mut *guard;
        let mut pkt_sink = FdPacketSink { fd: channel_fd };
        let mut ui_sink = QueueUiSink { queue: ui_queue };
        f(engine, &mut pkt_sink, &mut ui_sink)
    }

    fn update_safe_insets(&self, insets: SafeInsets) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.last_safe_insets == insets {
            return;
        }
        guard.last_safe_insets = insets;
        if let Some(queue) = &guard.ui_queue {
            queue.push(ActivityUiEvent::SafeInsetsChanged { insets });
        }
    }
}

struct FdPacketSink<'a> {
    fd: &'a mut Option<OwnedFd>,
}

impl PacketSink for FdPacketSink<'_> {
    fn send_packet(&mut self, bytes: &[u8]) {
        let Some(fd) = self.fd.as_ref() else {
            return;
        };
        if let Err(err) = send(fd, bytes, SendFlags::DONTWAIT | SendFlags::NOSIGNAL)
            && err != rustix::io::Errno::AGAIN
            && err != rustix::io::Errno::WOULDBLOCK
        {
            debug!("display input channel send failed ({err}); detaching dead fd");
            *self.fd = None;
        }
    }
}

struct QueueUiSink<'a> {
    queue: &'a Option<Arc<EventQueue>>,
}

impl UiEventSink for QueueUiSink<'_> {
    fn emit_ui(&mut self, event: ActivityUiEvent) {
        if let Some(queue) = self.queue {
            queue.push(event);
        }
    }
}

pub(crate) fn monotonic_ms() -> i64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid writable `timespec` for `CLOCK_MONOTONIC`.
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
    }
    ts.tv_sec * 1_000 + ts.tv_nsec / 1_000_000
}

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
                ui.emit_ui(ActivityUiEvent::SoftKeyboardVisibilityChanged { visible });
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

fn is_pointer_source(ev: &sys::GameActivityMotionEvent) -> bool {
    let src = ev.source;
    let is_mouse = (src & (sys::AINPUT_SOURCE_MOUSE as i32)) == (sys::AINPUT_SOURCE_MOUSE as i32);
    let is_rel = (src & (sys::AINPUT_SOURCE_MOUSE_RELATIVE as i32))
        == (sys::AINPUT_SOURCE_MOUSE_RELATIVE as i32);
    let is_pad =
        (src & (sys::AINPUT_SOURCE_TOUCHPAD as i32)) == (sys::AINPUT_SOURCE_TOUCHPAD as i32);
    let tool_mouse = ev.pointerCount > 0
        && ev.pointers[0].toolType == (sys::AMOTION_EVENT_TOOL_TYPE_MOUSE as i32);
    is_mouse || is_rel || is_pad || tool_mouse
}

fn process_motion_event(ev: &sys::GameActivityMotionEvent) {
    let action_masked = ev.action & (sys::AMOTION_EVENT_ACTION_MASK as i32);
    let action_index = ((ev.action & (sys::AMOTION_EVENT_ACTION_POINTER_INDEX_MASK as i32))
        >> (sys::AMOTION_EVENT_ACTION_POINTER_INDEX_SHIFT as i32)) as usize;

    if is_pointer_source(ev) {
        process_pointer_motion(ev, action_masked);
        return;
    }

    let max_ptrs = sys::GAMEACTIVITY_MAX_NUM_POINTERS_IN_MOTION_EVENT as usize;
    let count = (ev.pointerCount as usize).min(max_ptrs);
    if count == 0 && action_masked != crate::types::MOTION_ACTION_CANCEL {
        return;
    }

    let mut points = [TouchPoint {
        id: 0,
        x: 0.0,
        y: 0.0,
    }; sys::GAMEACTIVITY_MAX_NUM_POINTERS_IN_MOTION_EVENT as usize];

    if action_masked == MOTION_ACTION_MOVE
        && ev.historySize > 0
        && !ev.historicalEventTimesMillis.is_null()
    {
        for h in 0..ev.historySize {
            // SAFETY: `h < ev.historySize` and `historicalEventTimesMillis` is non-null.
            let hist_ms = unsafe { *ev.historicalEventTimesMillis.add(h as usize) };
            for (idx, dst) in points.iter_mut().take(count).enumerate() {
                // SAFETY: `idx < ev.pointerCount` and `h < ev.historySize`.
                let hx = unsafe {
                    sys::GameActivityMotionEvent_getHistoricalAxisValue(
                        ev,
                        sys::AMOTION_EVENT_AXIS_X as i32,
                        idx as i32,
                        h,
                    )
                };
                let hy = unsafe {
                    sys::GameActivityMotionEvent_getHistoricalAxisValue(
                        ev,
                        sys::AMOTION_EVENT_AXIS_Y as i32,
                        idx as i32,
                        h,
                    )
                };
                *dst = TouchPoint {
                    id: ev.pointers[idx].id,
                    x: hx,
                    y: hy,
                };
            }
            let sample = MotionSample {
                action: MOTION_ACTION_MOVE,
                action_index: 0,
                time_ms: hist_ms,
                points: &points[..count],
            };
            RuntimeState::global().with_engine(|engine, pkts, ui| {
                engine.process_touch(sample, pkts, ui);
            });
        }
    }

    for (idx, dst) in points.iter_mut().take(count).enumerate() {
        let p = &ev.pointers[idx];
        *dst = TouchPoint {
            id: p.id,
            x: p.axisValues[sys::AMOTION_EVENT_AXIS_X as usize],
            y: p.axisValues[sys::AMOTION_EVENT_AXIS_Y as usize],
        };
    }
    let sample = MotionSample {
        action: action_masked,
        action_index,
        time_ms: ev.eventTime,
        points: &points[..count],
    };
    RuntimeState::global().with_engine(|engine, pkts, ui| {
        engine.process_touch(sample, pkts, ui);
    });
}

fn process_pointer_motion(ev: &sys::GameActivityMotionEvent, action_masked: i32) {
    let relative = (ev.source & (sys::AINPUT_SOURCE_MOUSE_RELATIVE as i32))
        == (sys::AINPUT_SOURCE_MOUSE_RELATIVE as i32);
    let (x, y, vscroll, hscroll) = if ev.pointerCount > 0 {
        let p0 = &ev.pointers[0];
        // SAFETY: `p0` is a valid `GameActivityPointerAxes`.
        let vs = unsafe {
            sys::GameActivityPointerAxes_getAxisValue(p0, sys::AMOTION_EVENT_AXIS_VSCROLL as i32)
        };
        let hs = unsafe {
            sys::GameActivityPointerAxes_getAxisValue(p0, sys::AMOTION_EVENT_AXIS_HSCROLL as i32)
        };
        (
            p0.axisValues[sys::AMOTION_EVENT_AXIS_X as usize],
            p0.axisValues[sys::AMOTION_EVENT_AXIS_Y as usize],
            vs,
            hs,
        )
    } else {
        (0.0, 0.0, 0.0, 0.0)
    };
    let mouse_ev = PointerMotionEvent {
        action: action_masked,
        time_ms: ev.eventTime,
        x,
        y,
        vscroll,
        hscroll,
        button_state: ev.buttonState,
        relative,
    };
    RuntimeState::global().with_engine(|engine, pkts, _| engine.process_mouse(mouse_ev, pkts));
}

fn drain_input_buffers(app: *mut sys::android_app) {
    // SAFETY: `app` is valid on `android_main`'s thread.
    let input_buf = unsafe { sys::android_app_swap_input_buffers(app) };
    if input_buf.is_null() {
        return;
    }
    // SAFETY: `input_buf` is non-null and owned by this thread until `clear_*` returns.
    let buf = unsafe { &*input_buf };
    if buf.motionEventsCount > 0 && !buf.motionEvents.is_null() {
        let events =
            unsafe { std::slice::from_raw_parts(buf.motionEvents, buf.motionEventsCount as usize) };
        for ev in events {
            process_motion_event(ev);
        }
        unsafe { sys::android_app_clear_motion_events(input_buf) };
    }
    if buf.keyEventsCount > 0 && !buf.keyEvents.is_null() {
        let events =
            unsafe { std::slice::from_raw_parts(buf.keyEvents, buf.keyEventsCount as usize) };
        RuntimeState::global().with_engine(|engine, pkts, ui| {
            for ev in events {
                // `GameActivityKeyEvent_fromJava` scales `eventTime` to nanoseconds.
                let time_ms = ev.eventTime / 1_000_000;
                engine.process_key(
                    ev.action,
                    ev.scanCode,
                    ev.keyCode,
                    ev.repeatCount,
                    time_ms,
                    pkts,
                    ui,
                );
            }
        });
        unsafe { sys::android_app_clear_key_events(input_buf) };
    }
}

fn drain_text_input(activity: *mut sys::GameActivity) {
    let snapshots = RuntimeState::global().drain_ime_snapshots();
    if snapshots.is_empty() {
        return;
    }
    let now = monotonic_ms();
    let mut needs_reset = false;
    RuntimeState::global().with_engine(|engine, pkts, ui| {
        for snap in &snapshots {
            if engine.process_ime_snapshot(snap, now, pkts, ui) {
                needs_reset = true;
            }
        }
    });
    if needs_reset && !activity.is_null() {
        push_sentinel_state(activity);
    }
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
            .with_tag("RosettaActivity"),
    );
    if app.is_null() {
        warn!("android_main received null android_app");
        return;
    }

    let state = RuntimeState::global();
    // SAFETY: `app` is valid for the lifetime of `android_main`.
    unsafe {
        (*app).onAppCmd = Some(on_app_cmd);
        sys::GameActivityPointerAxes_enableAxis(sys::AMOTION_EVENT_AXIS_VSCROLL as i32);
        sys::GameActivityPointerAxes_enableAxis(sys::AMOTION_EVENT_AXIS_HSCROLL as i32);
        sys::android_app_set_motion_event_filter(app, Some(motion_event_filter));
        sys::android_app_set_key_event_filter(app, Some(key_event_filter));
        state.set_looper(Some((*app).looper));
        // `android_native_app_glue`'s default `onTextInputEvent` only sets `textInputState = 1`
        // without waking `ALooper`; override it to queue every snapshot in FIFO order and wake
        // `ALooper_pollOnce(-1)` immediately with zero idle polling.
        if !(*app).activity.is_null() && !(*(*app).activity).callbacks.is_null() {
            (*(*(*app).activity).callbacks).onTextInputEvent = Some(on_text_input_event);
        }
        refresh_cutout_insets((*app).activity);
    }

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
        if ident >= 0 && !source.is_null() {
            // SAFETY: `source` is an `android_poll_source*` registered by `android_native_app_glue`.
            unsafe {
                let poll = &*source.cast::<sys::android_poll_source>();
                if let Some(process) = poll.process {
                    process(app, source.cast::<sys::android_poll_source>());
                }
            }
        }
        if unsafe { (*app).destroyRequested != 0 } {
            break;
        }
        // SAFETY: `(*app).activity` is valid while `destroyRequested == 0`.
        state.drain_cmds(unsafe { (*app).activity });
        let now = monotonic_ms();
        state.with_engine(|engine, pkts, ui| engine.on_timer(now, pkts, ui));
        drain_input_buffers(app);
        // SAFETY: `(*app).activity` is valid while `destroyRequested == 0`.
        drain_text_input(unsafe { (*app).activity });
    }

    state.set_looper(None);
    let now = monotonic_ms();
    state.with_engine(|engine, pkts, ui| engine.release_all(now, pkts, ui));
}
