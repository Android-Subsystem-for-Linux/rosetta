//! Motion, pointer, hardware-key, and `GameTextInput` buffer draining for `android_main`.

use super::state::{RuntimeState, monotonic_ms};
use super::{push_sentinel_state, sys};
use crate::types::{MOTION_ACTION_MOVE, MotionSample, PointerMotionEvent, TouchPoint};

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
                // SAFETY: `idx < ev.pointerCount` and `h < ev.historySize`.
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
        // `GameActivityMotionEvent_fromJava` scales `eventTime` to nanoseconds.
        time_ms: ev.eventTime / 1_000_000,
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
    let mouse_ev = PointerMotionEvent {
        action: action_masked,
        // `GameActivityMotionEvent_fromJava` scales `eventTime` to nanoseconds.
        time_ms: ev.eventTime / 1_000_000,
        x,
        y,
        vscroll,
        hscroll,
        button_state: ev.buttonState,
        relative,
    };
    RuntimeState::global().with_engine(|engine, pkts, _| engine.process_mouse(mouse_ev, pkts));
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
    let mut needs_reset = false;
    RuntimeState::global().with_engine(|engine, pkts, ui| {
        for snap in &snapshots {
            if engine.process_ime_snapshot(snap, now, pkts, ui) {
                needs_reset = true;
                // Stop draining once the engine resets its baseline to the sentinel so later
                // queued snapshots from the pre-reset Android buffer do not diff against `""`
                // and duplicate the committed text before `push_sentinel_state` runs.
                break;
            }
        }
    });
    if needs_reset && !activity.is_null() {
        push_sentinel_state(activity);
    }
}
