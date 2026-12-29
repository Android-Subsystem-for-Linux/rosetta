use super::Harness;
use crate::evdev::{
    BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, DEV_REL_MOUSE, EV_KEY, EV_REL, REL_WHEEL_HI_RES, REL_X, REL_Y,
};
use crate::types::{
    BUTTON_PRIMARY, CapturedTouchpadSample, MOTION_ACTION_DOWN, MOTION_ACTION_MOVE,
    MOTION_ACTION_POINTER_DOWN, MOTION_ACTION_POINTER_UP, MOTION_ACTION_UP, MotionAxis,
    PointerMotionEvent, TouchMode, TouchPoint,
};

fn pad_sample<'a>(
    action: i32,
    time_ms: i64,
    points: &'a [TouchPoint],
    button_state: i32,
) -> CapturedTouchpadSample<'a> {
    CapturedTouchpadSample {
        device_id: 42,
        action,
        action_index: 0,
        time_ms,
        points,
        button_state,
        canceled: false,
    }
}

fn captured_harness() -> Harness {
    let mut h = Harness::new(TouchMode::Multitouch);
    h.engine.set_pointer_capture_active(true, 100, &mut h.pkts);
    h.engine
        .register_motion_range(42, MotionAxis::X, 0.0, 2000.0, 20.0);
    h.engine
        .register_motion_range(42, MotionAxis::Y, 0.0, 1300.0, 20.0);
    h.pkts.clear();
    h
}

#[test]
fn captured_touchpad_relative_motion_and_two_finger_scroll() {
    let mut h = captured_harness();
    let p0 = [TouchPoint {
        id: 0,
        x: 400.0,
        y: 400.0,
    }];
    let p1 = [TouchPoint {
        id: 0,
        x: 460.0,
        y: 400.0,
    }];
    let p2 = [TouchPoint {
        id: 0,
        x: 560.0,
        y: 440.0,
    }];
    h.engine
        .process_captured_touchpad(pad_sample(MOTION_ACTION_DOWN, 100, &p0, 0), &mut h.pkts);
    h.engine
        .process_captured_touchpad(pad_sample(MOTION_ACTION_MOVE, 116, &p1, 0), &mut h.pkts);
    h.engine
        .process_captured_touchpad(pad_sample(MOTION_ACTION_MOVE, 132, &p2, 0), &mut h.pkts);
    h.engine
        .process_captured_touchpad(pad_sample(MOTION_ACTION_UP, 150, &p2, 0), &mut h.pkts);
    assert!(h.pkts.evdev.iter().any(|e| {
        e.dev_idx == DEV_REL_MOUSE && e.ev_type == EV_REL && e.code == REL_X && e.value > 0
    }));
    assert!(h.pkts.evdev.iter().any(|e| {
        e.dev_idx == DEV_REL_MOUSE && e.ev_type == EV_REL && e.code == REL_Y && e.value > 0
    }));

    h.pkts.clear();
    let two_start = [
        TouchPoint {
            id: 0,
            x: 400.0,
            y: 600.0,
        },
        TouchPoint {
            id: 1,
            x: 600.0,
            y: 600.0,
        },
    ];
    let two_enter = [
        TouchPoint {
            id: 0,
            x: 400.0,
            y: 540.0,
        },
        TouchPoint {
            id: 1,
            x: 600.0,
            y: 540.0,
        },
    ];
    let two_scroll = [
        TouchPoint {
            id: 0,
            x: 400.0,
            y: 420.0,
        },
        TouchPoint {
            id: 1,
            x: 600.0,
            y: 420.0,
        },
    ];
    h.engine.process_captured_touchpad(
        pad_sample(MOTION_ACTION_DOWN, 200, &two_start[..1], 0),
        &mut h.pkts,
    );
    h.engine.process_captured_touchpad(
        pad_sample(MOTION_ACTION_POINTER_DOWN, 210, &two_start, 0),
        &mut h.pkts,
    );
    h.engine.process_captured_touchpad(
        pad_sample(MOTION_ACTION_MOVE, 226, &two_enter, 0),
        &mut h.pkts,
    );
    h.engine.process_captured_touchpad(
        pad_sample(MOTION_ACTION_MOVE, 242, &two_scroll, 0),
        &mut h.pkts,
    );
    h.engine.process_captured_touchpad(
        pad_sample(MOTION_ACTION_POINTER_UP, 260, &two_scroll, 0),
        &mut h.pkts,
    );
    h.engine.process_captured_touchpad(
        pad_sample(MOTION_ACTION_UP, 270, &two_scroll[..1], 0),
        &mut h.pkts,
    );
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_REL_MOUSE && e.code == REL_WHEEL_HI_RES)
    );
}

#[test]
fn captured_touchpad_taps_and_clickpad_button_release() {
    let mut h = captured_harness();
    let p0 = [TouchPoint {
        id: 0,
        x: 400.0,
        y: 400.0,
    }];
    let two = [
        TouchPoint {
            id: 0,
            x: 400.0,
            y: 600.0,
        },
        TouchPoint {
            id: 1,
            x: 600.0,
            y: 600.0,
        },
    ];
    let three = [
        TouchPoint {
            id: 0,
            x: 200.0,
            y: 400.0,
        },
        TouchPoint {
            id: 1,
            x: 400.0,
            y: 400.0,
        },
        TouchPoint {
            id: 2,
            x: 600.0,
            y: 400.0,
        },
    ];

    h.engine
        .process_captured_touchpad(pad_sample(MOTION_ACTION_DOWN, 400, &p0, 0), &mut h.pkts);
    h.engine
        .process_captured_touchpad(pad_sample(MOTION_ACTION_UP, 440, &p0, 0), &mut h.pkts);
    assert!(h.pkts.evdev.iter().any(|e| {
        e.dev_idx == DEV_REL_MOUSE && e.ev_type == EV_KEY && e.code == BTN_LEFT && e.value == 1
    }));

    h.pkts.clear();
    h.engine.process_captured_touchpad(
        pad_sample(MOTION_ACTION_DOWN, 500, &two[..1], 0),
        &mut h.pkts,
    );
    h.engine.process_captured_touchpad(
        pad_sample(MOTION_ACTION_POINTER_DOWN, 510, &two, 0),
        &mut h.pkts,
    );
    h.engine.process_captured_touchpad(
        pad_sample(MOTION_ACTION_POINTER_UP, 540, &two, 0),
        &mut h.pkts,
    );
    h.engine
        .process_captured_touchpad(pad_sample(MOTION_ACTION_UP, 550, &two[..1], 0), &mut h.pkts);
    assert!(h.pkts.evdev.iter().any(|e| {
        e.dev_idx == DEV_REL_MOUSE && e.ev_type == EV_KEY && e.code == BTN_RIGHT && e.value == 1
    }));

    h.pkts.clear();
    h.engine.process_captured_touchpad(
        pad_sample(MOTION_ACTION_DOWN, 600, &three[..1], 0),
        &mut h.pkts,
    );
    h.engine.process_captured_touchpad(
        pad_sample(MOTION_ACTION_POINTER_DOWN, 605, &three[..2], 0),
        &mut h.pkts,
    );
    h.engine.process_captured_touchpad(
        pad_sample(MOTION_ACTION_POINTER_DOWN, 610, &three, 0),
        &mut h.pkts,
    );
    h.engine.process_captured_touchpad(
        pad_sample(MOTION_ACTION_UP, 650, &three[..1], 0),
        &mut h.pkts,
    );
    assert!(h.pkts.evdev.iter().any(|e| {
        e.dev_idx == DEV_REL_MOUSE && e.ev_type == EV_KEY && e.code == BTN_MIDDLE && e.value == 1
    }));

    // Clickpad physical button press is released cleanly when pointer capture ends.
    h.pkts.clear();
    h.engine.process_captured_touchpad(
        pad_sample(MOTION_ACTION_DOWN, 700, &p0, BUTTON_PRIMARY),
        &mut h.pkts,
    );
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_REL_MOUSE && e.code == BTN_LEFT && e.value == 1)
    );
    h.pkts.clear();
    h.engine.set_pointer_capture_active(false, 720, &mut h.pkts);
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_REL_MOUSE && e.code == BTN_LEFT && e.value == 0)
    );
}

#[test]
fn relative_mouse_accumulates_fractional_deltas_and_ignores_nan() {
    let mut h = Harness::new(TouchMode::Multitouch);
    for i in 0..4 {
        h.engine.process_mouse(
            PointerMotionEvent {
                action: MOTION_ACTION_MOVE,
                time_ms: 100 + i * 2,
                x: 0.4,
                y: f32::NAN,
                vscroll: 0.0,
                hscroll: 0.0,
                button_state: 0,
                relative: true,
            },
            &mut h.pkts,
        );
    }
    let total_x: i32 = h
        .pkts
        .evdev
        .iter()
        .filter(|e| e.dev_idx == DEV_REL_MOUSE && e.code == REL_X)
        .map(|e| e.value)
        .sum();
    assert_eq!(total_x, 2);
}

#[test]
fn captured_touchpad_three_finger_swipe_suppresses_middle_tap() {
    let mut h = captured_harness();
    let three = [
        TouchPoint {
            id: 0,
            x: 200.0,
            y: 400.0,
        },
        TouchPoint {
            id: 1,
            x: 400.0,
            y: 400.0,
        },
        TouchPoint {
            id: 2,
            x: 600.0,
            y: 400.0,
        },
    ];
    let three_moved = [
        TouchPoint {
            id: 0,
            x: 300.0,
            y: 400.0,
        },
        TouchPoint {
            id: 1,
            x: 500.0,
            y: 400.0,
        },
        TouchPoint {
            id: 2,
            x: 700.0,
            y: 400.0,
        },
    ];
    h.engine.process_captured_touchpad(
        pad_sample(MOTION_ACTION_DOWN, 800, &three[..1], 0),
        &mut h.pkts,
    );
    h.engine.process_captured_touchpad(
        pad_sample(MOTION_ACTION_POINTER_DOWN, 805, &three[..2], 0),
        &mut h.pkts,
    );
    h.engine.process_captured_touchpad(
        pad_sample(MOTION_ACTION_POINTER_DOWN, 810, &three, 0),
        &mut h.pkts,
    );
    h.engine.process_captured_touchpad(
        pad_sample(MOTION_ACTION_MOVE, 826, &three_moved, 0),
        &mut h.pkts,
    );
    h.engine.process_captured_touchpad(
        pad_sample(MOTION_ACTION_UP, 845, &three_moved[..1], 0),
        &mut h.pkts,
    );
    assert!(!h.pkts.evdev.iter().any(|e| e.code == BTN_MIDDLE));
}
