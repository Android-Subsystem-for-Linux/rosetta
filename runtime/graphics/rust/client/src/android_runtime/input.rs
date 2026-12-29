//! Motion, pointer, captured touchpad, stylus/tablet, hardware-key, and `GameTextInput` buffer
//! draining for `android_main`.

use super::state::{RuntimeState, monotonic_ms};
use super::{push_sentinel_state, sys};
use crate::types::{
    AMOTION_EVENT_FLAG_CANCELED, CapturedTouchpadSample, MOTION_ACTION_CANCEL,
    MOTION_ACTION_HOVER_EXIT, MOTION_ACTION_HOVER_MOVE, MOTION_ACTION_MOVE, MOTION_ACTION_SCROLL,
    MotionSample, PointerMotionEvent, StylusSample, StylusTool, TouchPoint,
};

const MAX_PTRS: usize = sys::GAMEACTIVITY_MAX_NUM_POINTERS_IN_MOTION_EVENT as usize;

fn has_source(source: i32, flag: u32) -> bool {
    let f = flag as i32;
    (source & f) == f
}

fn is_stylus_tool(tool_type: i32) -> bool {
    tool_type == (sys::AMOTION_EVENT_TOOL_TYPE_STYLUS as i32)
        || tool_type == (sys::AMOTION_EVENT_TOOL_TYPE_ERASER as i32)
}

fn is_stylus_event(ev: &sys::GameActivityMotionEvent) -> bool {
    const STYLUS_SOURCE_BITS: i32 = ((sys::AINPUT_SOURCE_STYLUS
        | sys::AINPUT_SOURCE_BLUETOOTH_STYLUS)
        & !sys::AINPUT_SOURCE_CLASS_MASK) as i32;
    if (ev.source & STYLUS_SOURCE_BITS) != 0 {
        return true;
    }
    let count = (ev.pointerCount as usize).min(MAX_PTRS);
    ev.pointers[..count]
        .iter()
        .any(|p| is_stylus_tool(p.toolType))
}

fn is_pointer_source(ev: &sys::GameActivityMotionEvent) -> bool {
    let tool_mouse = ev.pointerCount > 0
        && ev.pointers[0].toolType == (sys::AMOTION_EVENT_TOOL_TYPE_MOUSE as i32);
    has_source(ev.source, sys::AINPUT_SOURCE_MOUSE)
        || has_source(ev.source, sys::AINPUT_SOURCE_MOUSE_RELATIVE)
        || has_source(ev.source, sys::AINPUT_SOURCE_TOUCHPAD)
        || tool_mouse
}

fn fill_historical_points(
    ev: &sys::GameActivityMotionEvent,
    count: usize,
    hist_idx: i32,
    points: &mut [TouchPoint; MAX_PTRS],
) {
    for (idx, dst) in points.iter_mut().take(count).enumerate() {
        // SAFETY: `idx < ev.pointerCount` and `hist_idx < ev.historySize`.
        let hx = unsafe {
            sys::GameActivityMotionEvent_getHistoricalAxisValue(
                ev,
                sys::AMOTION_EVENT_AXIS_X as i32,
                idx as i32,
                hist_idx,
            )
        };
        // SAFETY: `idx < ev.pointerCount` and `hist_idx < ev.historySize`.
        let hy = unsafe {
            sys::GameActivityMotionEvent_getHistoricalAxisValue(
                ev,
                sys::AMOTION_EVENT_AXIS_Y as i32,
                idx as i32,
                hist_idx,
            )
        };
        *dst = TouchPoint {
            id: ev.pointers[idx].id,
            x: hx,
            y: hy,
        };
    }
}

fn fill_current_points(
    ev: &sys::GameActivityMotionEvent,
    count: usize,
    points: &mut [TouchPoint; MAX_PTRS],
) {
    for (idx, dst) in points.iter_mut().take(count).enumerate() {
        let p = &ev.pointers[idx];
        *dst = TouchPoint {
            id: p.id,
            x: p.axisValues[sys::AMOTION_EVENT_AXIS_X as usize],
            y: p.axisValues[sys::AMOTION_EVENT_AXIS_Y as usize],
        };
    }
}

fn process_motion_event(ev: &sys::GameActivityMotionEvent) {
    let action_masked = ev.action & (sys::AMOTION_EVENT_ACTION_MASK as i32);
    let action_index = ((ev.action & (sys::AMOTION_EVENT_ACTION_POINTER_INDEX_MASK as i32))
        >> (sys::AMOTION_EVENT_ACTION_POINTER_INDEX_SHIFT as i32)) as usize;
    let canceled = (ev.flags & AMOTION_EVENT_FLAG_CANCELED) != 0;

    if is_stylus_event(ev) {
        process_stylus_motion(ev, action_masked, action_index, canceled);
        return;
    }

    let is_pad = has_source(ev.source, sys::AINPUT_SOURCE_TOUCHPAD);
    let is_rel = has_source(ev.source, sys::AINPUT_SOURCE_MOUSE_RELATIVE);
    if is_pad && !is_rel {
        let handled = RuntimeState::global().with_engine(|engine, pkts, _| {
            if !engine.is_pointer_capture_active() {
                return false;
            }
            dispatch_captured_touchpad(ev, action_masked, action_index, canceled, engine, pkts);
            true
        });
        if handled {
            return;
        }
    }

    if is_pointer_source(ev) {
        process_pointer_motion(ev, action_masked);
        return;
    }

    process_touch_motion(ev, action_masked, action_index, canceled);
}

fn process_touch_motion(
    ev: &sys::GameActivityMotionEvent,
    action_masked: i32,
    action_index: usize,
    canceled: bool,
) {
    let count = (ev.pointerCount as usize).min(MAX_PTRS);
    if count == 0 && action_masked != MOTION_ACTION_CANCEL {
        return;
    }
    let mut points = [TouchPoint {
        id: 0,
        x: 0.0,
        y: 0.0,
    }; MAX_PTRS];

    RuntimeState::global().with_engine(|engine, pkts, ui| {
        if action_masked == MOTION_ACTION_MOVE
            && ev.historySize > 0
            && !ev.historicalEventTimesMillis.is_null()
        {
            for h in 0..ev.historySize {
                // SAFETY: `h < ev.historySize` and `historicalEventTimesMillis` is non-null.
                let hist_ms = unsafe { *ev.historicalEventTimesMillis.add(h as usize) };
                fill_historical_points(ev, count, h, &mut points);
                let sample = MotionSample {
                    action: MOTION_ACTION_MOVE,
                    action_index: 0,
                    time_ms: hist_ms,
                    points: &points[..count],
                    canceled: false,
                };
                engine.process_touch(sample, pkts, ui);
            }
        }

        fill_current_points(ev, count, &mut points);
        let sample = MotionSample {
            action: action_masked,
            action_index,
            // `GameActivity`'s `onTouchEvent_native` stores Java `MotionEvent.getEventTime()` (ms)
            // verbatim in `eventTime`, matching `historicalEventTimesMillis` and `monotonic_ms()`.
            time_ms: ev.eventTime,
            points: &points[..count],
            canceled,
        };
        engine.process_touch(sample, pkts, ui);
    });
}

fn dispatch_captured_touchpad(
    ev: &sys::GameActivityMotionEvent,
    action_masked: i32,
    action_index: usize,
    canceled: bool,
    engine: &mut crate::engine::InputEngine,
    pkts: &mut dyn crate::types::PacketSink,
) {
    let count = (ev.pointerCount as usize).min(MAX_PTRS);
    let mut points = [TouchPoint {
        id: 0,
        x: 0.0,
        y: 0.0,
    }; MAX_PTRS];

    if action_masked == MOTION_ACTION_MOVE
        && count > 0
        && ev.historySize > 0
        && !ev.historicalEventTimesMillis.is_null()
    {
        for h in 0..ev.historySize {
            // SAFETY: `h < ev.historySize` and `historicalEventTimesMillis` is non-null.
            let hist_ms = unsafe { *ev.historicalEventTimesMillis.add(h as usize) };
            fill_historical_points(ev, count, h, &mut points);
            let sample = CapturedTouchpadSample {
                device_id: ev.deviceId,
                action: MOTION_ACTION_MOVE,
                action_index: 0,
                time_ms: hist_ms,
                points: &points[..count],
                button_state: ev.buttonState,
                canceled: false,
            };
            engine.process_captured_touchpad(sample, pkts);
        }
    }

    fill_current_points(ev, count, &mut points);
    let sample = CapturedTouchpadSample {
        device_id: ev.deviceId,
        action: action_masked,
        action_index,
        time_ms: ev.eventTime,
        points: &points[..count],
        button_state: ev.buttonState,
        canceled,
    };
    engine.process_captured_touchpad(sample, pkts);
}

fn drain_pointer_history(
    ev: &sys::GameActivityMotionEvent,
    action_masked: i32,
    relative: bool,
    engine: &mut crate::engine::InputEngine,
    pkts: &mut dyn crate::types::PacketSink,
) {
    let hist_action = if action_masked == MOTION_ACTION_HOVER_MOVE {
        MOTION_ACTION_HOVER_MOVE
    } else {
        MOTION_ACTION_MOVE
    };
    let hist_buttons = engine.current_mouse_buttons(relative);
    for h in 0..ev.historySize {
        // SAFETY: `h < ev.historySize` and `historicalEventTimesMillis` is non-null.
        let hist_ms = unsafe { *ev.historicalEventTimesMillis.add(h as usize) };
        // SAFETY: `ev.pointerCount > 0` and `h < ev.historySize`.
        let hx = unsafe {
            sys::GameActivityMotionEvent_getHistoricalAxisValue(
                ev,
                sys::AMOTION_EVENT_AXIS_X as i32,
                0,
                h,
            )
        };
        // SAFETY: `ev.pointerCount > 0` and `h < ev.historySize`.
        let hy = unsafe {
            sys::GameActivityMotionEvent_getHistoricalAxisValue(
                ev,
                sys::AMOTION_EVENT_AXIS_Y as i32,
                0,
                h,
            )
        };
        engine.process_mouse(
            PointerMotionEvent {
                action: hist_action,
                time_ms: hist_ms,
                x: hx,
                y: hy,
                vscroll: 0.0,
                hscroll: 0.0,
                button_state: hist_buttons,
                relative,
            },
            pkts,
        );
    }
}

fn process_pointer_motion(ev: &sys::GameActivityMotionEvent, action_masked: i32) {
    let relative = has_source(ev.source, sys::AINPUT_SOURCE_MOUSE_RELATIVE);
    let drain_history = ev.pointerCount > 0
        && ev.historySize > 0
        && !ev.historicalEventTimesMillis.is_null()
        && action_masked != MOTION_ACTION_SCROLL
        && (relative || matches!(action_masked, MOTION_ACTION_MOVE | MOTION_ACTION_HOVER_MOVE));

    let (x, y, vscroll, hscroll) = if ev.pointerCount > 0 {
        let p0 = &ev.pointers[0];
        // SAFETY: `p0` is a valid `GameActivityPointerAxes`.
        let vs = unsafe {
            sys::GameActivityPointerAxes_getAxisValue(p0, sys::AMOTION_EVENT_AXIS_VSCROLL as i32)
        };
        // SAFETY: `p0` is a valid `GameActivityPointerAxes`.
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

    RuntimeState::global().with_engine(|engine, pkts, _| {
        if drain_history {
            drain_pointer_history(ev, action_masked, relative, engine, pkts);
        }
        engine.process_mouse(
            PointerMotionEvent {
                action: action_masked,
                time_ms: ev.eventTime,
                x,
                y,
                vscroll,
                hscroll,
                button_state: ev.buttonState,
                relative,
            },
            pkts,
        );
    });
}

fn read_stylus_historical(
    ev: &sys::GameActivityMotionEvent,
    ptr_idx: i32,
    hist_idx: i32,
    action: i32,
    tool: StylusTool,
) -> StylusSample {
    // SAFETY: Caller guarantees `hist_idx < ev.historySize`, `ptr_idx < ev.pointerCount`, and
    // `historicalEventTimesMillis` is non-null.
    unsafe {
        let hist_ms = *ev.historicalEventTimesMillis.add(hist_idx as usize);
        let get = |axis: u32| {
            sys::GameActivityMotionEvent_getHistoricalAxisValue(ev, axis as i32, ptr_idx, hist_idx)
        };
        StylusSample {
            device_id: ev.deviceId,
            action,
            time_ms: hist_ms,
            x: get(sys::AMOTION_EVENT_AXIS_X),
            y: get(sys::AMOTION_EVENT_AXIS_Y),
            pressure: get(sys::AMOTION_EVENT_AXIS_PRESSURE),
            tilt: get(sys::AMOTION_EVENT_AXIS_TILT),
            orientation: get(sys::AMOTION_EVENT_AXIS_ORIENTATION),
            distance: get(sys::AMOTION_EVENT_AXIS_DISTANCE),
            button_state: ev.buttonState,
            tool,
            canceled: false,
        }
    }
}

fn read_stylus_current(
    ev: &sys::GameActivityMotionEvent,
    ptr_idx: usize,
    action: i32,
    tool: StylusTool,
    canceled: bool,
) -> StylusSample {
    if ptr_idx >= (ev.pointerCount as usize).min(MAX_PTRS) {
        return StylusSample {
            device_id: ev.deviceId,
            action,
            time_ms: ev.eventTime,
            x: 0.0,
            y: 0.0,
            pressure: 0.0,
            tilt: 0.0,
            orientation: 0.0,
            distance: 0.0,
            button_state: ev.buttonState,
            tool,
            canceled,
        };
    }
    let p = &ev.pointers[ptr_idx];
    // SAFETY: `p` is a valid `GameActivityPointerAxes` inside `ev.pointers[..count]`.
    unsafe {
        let get = |axis: u32| sys::GameActivityPointerAxes_getAxisValue(p, axis as i32);
        StylusSample {
            device_id: ev.deviceId,
            action,
            time_ms: ev.eventTime,
            x: p.axisValues[sys::AMOTION_EVENT_AXIS_X as usize],
            y: p.axisValues[sys::AMOTION_EVENT_AXIS_Y as usize],
            pressure: get(sys::AMOTION_EVENT_AXIS_PRESSURE),
            tilt: get(sys::AMOTION_EVENT_AXIS_TILT),
            orientation: get(sys::AMOTION_EVENT_AXIS_ORIENTATION),
            distance: get(sys::AMOTION_EVENT_AXIS_DISTANCE),
            button_state: ev.buttonState,
            tool,
            canceled,
        }
    }
}

fn process_stylus_motion(
    ev: &sys::GameActivityMotionEvent,
    action_masked: i32,
    action_index: usize,
    canceled: bool,
) {
    let count = (ev.pointerCount as usize).min(MAX_PTRS);
    if count == 0
        && !matches!(
            action_masked,
            MOTION_ACTION_CANCEL | MOTION_ACTION_HOVER_EXIT
        )
    {
        return;
    }
    let ptr_idx = ev.pointers[..count]
        .iter()
        .position(|p| is_stylus_tool(p.toolType))
        .unwrap_or(0);
    let Some(effective_action) =
        crate::stylus::normalize_stylus_action(action_masked, action_index, ptr_idx)
    else {
        return;
    };
    let tool = if count > 0
        && ev.pointers[ptr_idx].toolType == (sys::AMOTION_EVENT_TOOL_TYPE_ERASER as i32)
    {
        StylusTool::Eraser
    } else {
        StylusTool::Pen
    };

    RuntimeState::global().with_engine(|engine, pkts, ui| {
        if count > 0
            && matches!(
                effective_action,
                MOTION_ACTION_MOVE | MOTION_ACTION_HOVER_MOVE
            )
            && ev.historySize > 0
            && !ev.historicalEventTimesMillis.is_null()
        {
            for h in 0..ev.historySize {
                let sample = read_stylus_historical(ev, ptr_idx as i32, h, effective_action, tool);
                engine.process_stylus(sample, pkts, ui);
            }
        }
        let sample = read_stylus_current(ev, ptr_idx, effective_action, tool, canceled);
        engine.process_stylus(sample, pkts, ui);
    });
}

pub(super) fn drain_input_buffers(app: *mut sys::android_app) {
    // SAFETY: `app` is valid on `android_main`'s thread.
    let input_buf = unsafe { sys::android_app_swap_input_buffers(app) };
    if input_buf.is_null() {
        return;
    }
    // SAFETY: `input_buf` is non-null and owned by this thread until `clear_*` returns.
    let buf = unsafe { &*input_buf };
    if buf.motionEventsCount > 0 && !buf.motionEvents.is_null() {
        // SAFETY: `motionEvents` points to `motionEventsCount` valid motion events until cleared.
        let events =
            unsafe { std::slice::from_raw_parts(buf.motionEvents, buf.motionEventsCount as usize) };
        for ev in events {
            process_motion_event(ev);
        }
        // SAFETY: `input_buf` is exclusively owned by this thread during drain.
        unsafe { sys::android_app_clear_motion_events(input_buf) };
    }
    if buf.keyEventsCount > 0 && !buf.keyEvents.is_null() {
        // SAFETY: `keyEvents` points to `keyEventsCount` valid key events until cleared.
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
        // SAFETY: `input_buf` is exclusively owned by this thread during drain.
        unsafe { sys::android_app_clear_key_events(input_buf) };
    }
}

pub(super) fn drain_text_input(activity: *mut sys::GameActivity) {
    let snapshots = RuntimeState::global().drain_ime_snapshots();
    if snapshots.is_empty() {
        return;
    }
    let now = monotonic_ms();
    let needs_reset = RuntimeState::global()
        .with_engine(|engine, pkts, ui| engine.process_ime_snapshots(&snapshots, now, pkts, ui));
    if needs_reset && !activity.is_null() {
        push_sentinel_state(activity);
    }
}
