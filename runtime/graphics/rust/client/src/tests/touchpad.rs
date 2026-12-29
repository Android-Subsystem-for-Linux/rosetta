use super::Harness;
use crate::evdev::{
    ABS_MT_POSITION_X, ABS_MT_POSITION_Y, ABS_MT_SLOT, ABS_MT_TOOL_TYPE, ABS_MT_TRACKING_ID, ABS_X,
    ABS_Y, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_TOOL_DOUBLETAP, BTN_TOOL_FINGER, BTN_TOOL_QUADTAP,
    BTN_TOOL_QUINTTAP, BTN_TOOL_TRIPLETAP, BTN_TOUCH, DEV_REL_MOUSE, DEV_TOUCHPAD, EV_ABS, EV_KEY,
    MT_TOOL_FINGER, MT_TOOL_PALM,
};
use crate::types::{
    BUTTON_PRIMARY, BUTTON_SECONDARY, BUTTON_TERTIARY, CapturedTouchpadSample, DisplayInputEvent,
    MOTION_ACTION_BUTTON_PRESS, MOTION_ACTION_BUTTON_RELEASE, MOTION_ACTION_CANCEL,
    MOTION_ACTION_DOWN, MOTION_ACTION_MOVE, MOTION_ACTION_POINTER_DOWN, MOTION_ACTION_POINTER_UP,
    MOTION_ACTION_UP, MotionAxis, StylusSample, StylusTool, TabletConfig, TabletMode, TouchMode,
    TouchPoint,
};

const ALL_TOOL_KEYS: [u16; 5] = [
    BTN_TOOL_FINGER,
    BTN_TOOL_DOUBLETAP,
    BTN_TOOL_TRIPLETAP,
    BTN_TOOL_QUADTAP,
    BTN_TOOL_QUINTTAP,
];

fn captured_sample<'a>(
    device_id: i32,
    action: i32,
    action_index: usize,
    time_ms: i64,
    points: &'a [TouchPoint],
    button_state: i32,
) -> CapturedTouchpadSample<'a> {
    CapturedTouchpadSample {
        device_id,
        action,
        action_index,
        time_ms,
        points,
        button_state,
        canceled: false,
    }
}

fn find_pad_abs(h: &Harness, code: u16) -> i32 {
    h.pkts
        .evdev
        .iter()
        .find(|e| e.dev_idx == DEV_TOUCHPAD && e.ev_type == EV_ABS && e.code == code)
        .unwrap_or_else(|| panic!("missing ABS code {code:#x} on DEV_TOUCHPAD"))
        .value
}

fn has_evdev(h: &Harness, dev_idx: u8, code: u16, value: i32) -> bool {
    h.pkts
        .evdev
        .iter()
        .any(|e| e.dev_idx == dev_idx && e.code == code && e.value == value)
}

#[test]
fn companion_touchpad_isotropic_400mm_centering_on_phone_and_large_tablet() {
    // Phone: 1000x2000 @ 254 dpi (10 px/mm) -> 100x200 mm surface.
    let mut h = Harness::new(TouchMode::Multitouch);
    h.engine
        .set_view_metrics(1000, 2000, 2.0, 254.0, 254.0, &mut h.ui);
    h.engine
        .set_companion_mode(true, 100, &mut h.pkts, &mut h.ui);
    h.pkts.clear();

    h.frame(MOTION_ACTION_DOWN, 110, &[(500.0, 1000.0)], 0);
    assert_eq!(find_pad_abs(&h, ABS_MT_TOOL_TYPE), MT_TOOL_FINGER);
    assert_eq!(find_pad_abs(&h, ABS_MT_POSITION_X), 20_000);
    assert_eq!(find_pad_abs(&h, ABS_MT_POSITION_Y), 20_000);
    assert_eq!(find_pad_abs(&h, ABS_X), 20_000);
    assert_eq!(find_pad_abs(&h, ABS_Y), 20_000);
    assert!(has_evdev(&h, DEV_TOUCHPAD, BTN_TOUCH, 1));

    // +10 mm (+100 px) moves exactly +1000 units in both X and Y.
    h.pkts.clear();
    h.frame(MOTION_ACTION_MOVE, 120, &[(600.0, 1100.0)], 0);
    assert_eq!(find_pad_abs(&h, ABS_MT_POSITION_X), 21_000);
    assert_eq!(find_pad_abs(&h, ABS_MT_POSITION_Y), 21_000);
    assert_eq!(find_pad_abs(&h, ABS_X), 21_000);
    assert_eq!(find_pad_abs(&h, ABS_Y), 21_000);
    h.frame(MOTION_ACTION_UP, 130, &[(600.0, 1100.0)], 0);

    // 14.6" tablet: 2960x1848 @ 239 dpi (~314.6x196.4 mm) fits unclipped and clears 32 mm edges.
    h.engine
        .set_view_metrics(2960, 1848, 2.0, 239.0, 239.0, &mut h.ui);
    h.pkts.clear();
    h.frame(MOTION_ACTION_DOWN, 200, &[(0.0, 0.0)], 0);
    let (left_x, top_y) = (
        find_pad_abs(&h, ABS_MT_POSITION_X),
        find_pad_abs(&h, ABS_MT_POSITION_Y),
    );
    assert!((3_501..5_000).contains(&left_x), "left_x={left_x}");
    assert!((9_000..11_000).contains(&top_y), "top_y={top_y}");

    h.pkts.clear();
    h.frame(MOTION_ACTION_MOVE, 210, &[(2960.0, 1848.0)], 0);
    let (right_x, bottom_y) = (
        find_pad_abs(&h, ABS_MT_POSITION_X),
        find_pad_abs(&h, ABS_MT_POSITION_Y),
    );
    assert!((35_000..36_500).contains(&right_x), "right_x={right_x}");
    assert!((29_000..31_000).contains(&bottom_y), "bottom_y={bottom_y}");

    // Out-of-bounds extremes clamp strictly to [3500, 36500] (clearing 32 mm palm zone).
    h.pkts.clear();
    h.frame(MOTION_ACTION_MOVE, 220, &[(-5000.0, 10_000.0)], 0);
    assert_eq!(find_pad_abs(&h, ABS_MT_POSITION_X), 3_500);
    assert_eq!(find_pad_abs(&h, ABS_MT_POSITION_Y), 36_500);
}

#[test]
fn touchpad_btn_tool_finger_to_quinttap_strictly_mutually_exclusive() {
    assert_eq!(BTN_TOOL_QUINTTAP, 0x148);
    let mut h = Harness::new(TouchMode::Multitouch);
    h.engine
        .set_companion_mode(true, 100, &mut h.pkts, &mut h.ui);
    h.pkts.clear();

    let mut held_tools = [false; 5];
    let mut apply_and_check = |h: &mut Harness, expected: Option<u16>| {
        for ev in &h.pkts.evdev {
            if ev.dev_idx == DEV_TOUCHPAD
                && ev.ev_type == EV_KEY
                && let Some(idx) = ALL_TOOL_KEYS.iter().position(|&k| k == ev.code)
            {
                held_tools[idx] = ev.value != 0;
            }
        }
        let active: Vec<u16> = ALL_TOOL_KEYS
            .iter()
            .zip(held_tools)
            .filter_map(|(&k, on)| on.then_some(k))
            .collect();
        let want: Vec<u16> = expected.into_iter().collect();
        assert_eq!(active, want, "tool keys mismatch");
        h.pkts.clear();
    };

    let pts = [
        (200.0, 400.0),
        (300.0, 400.0),
        (400.0, 400.0),
        (500.0, 400.0),
        (600.0, 400.0),
        (700.0, 400.0),
    ];
    let expected = [
        Some(BTN_TOOL_FINGER),
        Some(BTN_TOOL_DOUBLETAP),
        Some(BTN_TOOL_TRIPLETAP),
        Some(BTN_TOOL_QUADTAP),
        Some(BTN_TOOL_QUINTTAP),
        Some(BTN_TOOL_QUINTTAP),
    ];
    for i in 0..6 {
        let action = if i == 0 {
            MOTION_ACTION_DOWN
        } else {
            MOTION_ACTION_POINTER_DOWN
        };
        h.frame(action, 110 + i as i64 * 10, &pts[..=i], i);
        apply_and_check(&mut h, expected[i]);
    }
    for i in (0..6).rev() {
        let action = if i == 0 {
            MOTION_ACTION_UP
        } else {
            MOTION_ACTION_POINTER_UP
        };
        h.frame(action, 200 + (6 - i) as i64 * 10, &pts[..=i], i);
        apply_and_check(&mut h, if i == 0 { None } else { expected[i - 1] });
    }
}

#[test]
fn companion_mode_entry_disarms_gestures_and_locks_zoom() {
    let mut h = Harness::new(TouchMode::TouchPointer);
    h.engine.set_viewport_zoom(2.5, &mut h.ui);
    h.engine.set_one_shot_right_click(true, &mut h.ui);
    h.engine.set_drag_lock(true, 50, &mut h.pkts, &mut h.ui);
    h.pkts.clear();
    h.ui.clear();

    h.engine
        .set_companion_mode(true, 100, &mut h.pkts, &mut h.ui);
    assert!(!h.engine.is_one_shot_right_click_armed());
    assert!(!h.engine.is_drag_locked());
    assert_eq!(h.engine.viewport().zoom, 1.0);
    h.engine.set_viewport_zoom(2.0, &mut h.ui);
    assert_eq!(h.engine.viewport().zoom, 1.0);
    assert!(has_evdev(&h, DEV_REL_MOUSE, BTN_LEFT, 0));
    assert!(
        h.ui.ui
            .contains(&DisplayInputEvent::DragLockChanged { locked: false })
    );
    assert!(
        h.ui.ui
            .contains(&DisplayInputEvent::OneShotRightClickChanged { armed: false })
    );
    assert_eq!(h.engine.next_deadline_ms(), None);
}

#[test]
fn touchpad_dual_source_slot_isolation_across_capture_and_companion_lifecycles() {
    let mut h = Harness::new(TouchMode::Multitouch);
    h.engine
        .set_companion_mode(true, 100, &mut h.pkts, &mut h.ui);
    h.engine.set_pointer_capture_active(true, 110, &mut h.pkts);
    h.pkts.clear();

    // Same pointer id=0 from Phone and Captured(42) get distinct slots (0 vs 1).
    h.frame(MOTION_ACTION_DOWN, 120, &[(500.0, 1000.0)], 0);
    assert_eq!(find_pad_abs(&h, ABS_MT_SLOT), 0);

    let cap_pt = [TouchPoint {
        id: 0,
        x: 500.0,
        y: 500.0,
    }];
    h.pkts.clear();
    h.engine.process_captured_touchpad(
        captured_sample(42, MOTION_ACTION_DOWN, 0, 130, &cap_pt, BUTTON_PRIMARY),
        &mut h.pkts,
    );
    assert_eq!(find_pad_abs(&h, ABS_MT_SLOT), 1);
    assert!(has_evdev(&h, DEV_TOUCHPAD, BTN_TOOL_DOUBLETAP, 1));

    // set_pointer_capture_active(false) cancels ONLY Captured(_) slot 1 + captured button.
    h.pkts.clear();
    h.engine.set_pointer_capture_active(false, 140, &mut h.pkts);
    assert!(has_evdev(&h, DEV_TOUCHPAD, ABS_MT_SLOT, 1));
    assert!(has_evdev(&h, DEV_TOUCHPAD, ABS_MT_TOOL_TYPE, MT_TOOL_PALM));
    assert!(has_evdev(&h, DEV_TOUCHPAD, BTN_TOOL_FINGER, 1));
    assert!(!has_evdev(&h, DEV_TOUCHPAD, BTN_TOUCH, 0));
    assert!(has_evdev(&h, DEV_REL_MOUSE, BTN_LEFT, 0));

    // Re-add captured contact; leaving companion mode cancels ONLY Phone slot 0.
    h.engine.set_pointer_capture_active(true, 150, &mut h.pkts);
    h.engine.process_captured_touchpad(
        captured_sample(42, MOTION_ACTION_DOWN, 0, 160, &cap_pt, 0),
        &mut h.pkts,
    );
    h.pkts.clear();
    h.engine
        .set_companion_mode(false, 170, &mut h.pkts, &mut h.ui);
    assert!(has_evdev(&h, DEV_TOUCHPAD, ABS_MT_SLOT, 0));
    assert!(has_evdev(&h, DEV_TOUCHPAD, ABS_MT_TOOL_TYPE, MT_TOOL_PALM));
    assert!(has_evdev(&h, DEV_TOUCHPAD, BTN_TOOL_FINGER, 1));
    assert!(!has_evdev(&h, DEV_TOUCHPAD, BTN_TOUCH, 0));

    // release_all cancels remaining Captured contact and clears BTN_TOUCH.
    h.pkts.clear();
    h.engine.release_all(200, &mut h.pkts, &mut h.ui);
    assert!(has_evdev(&h, DEV_TOUCHPAD, ABS_MT_TRACKING_ID, -1));
    assert!(has_evdev(&h, DEV_TOUCHPAD, BTN_TOUCH, 0));
}

#[test]
fn stylus_active_and_pen_only_cancel_only_phone_touchpad_slots() {
    let mut h = Harness::new(TouchMode::Multitouch);
    h.engine
        .set_companion_mode(true, 100, &mut h.pkts, &mut h.ui);
    h.engine.set_pointer_capture_active(true, 110, &mut h.pkts);
    let cap_pt = [TouchPoint {
        id: 0,
        x: 500.0,
        y: 500.0,
    }];
    h.engine.process_captured_touchpad(
        captured_sample(42, MOTION_ACTION_DOWN, 0, 120, &cap_pt, 0),
        &mut h.pkts,
    );
    h.frame(MOTION_ACTION_DOWN, 130, &[(500.0, 1000.0)], 0);

    // StylusPalmSignal::Active cancels Phone slot 1 while keeping Captured slot 0 alive.
    h.pkts.clear();
    h.stylus(StylusSample {
        device_id: 7,
        action: MOTION_ACTION_DOWN,
        time_ms: 140,
        x: 500.0,
        y: 1000.0,
        pressure: 0.6,
        tilt: 0.0,
        orientation: 0.0,
        distance: 0.0,
        button_state: 0,
        tool: StylusTool::Pen,
        canceled: false,
    });
    assert!(has_evdev(&h, DEV_TOUCHPAD, ABS_MT_SLOT, 1));
    assert!(has_evdev(&h, DEV_TOUCHPAD, ABS_MT_TOOL_TYPE, MT_TOOL_PALM));
    assert!(!has_evdev(&h, DEV_TOUCHPAD, BTN_TOUCH, 0));

    // After stylus lifts + cooldown passes, TabletMode::PenOnly cancels Phone but keeps Captured.
    h.engine.release_all(150, &mut h.pkts, &mut h.ui);
    h.engine.set_pointer_capture_active(true, 160, &mut h.pkts);
    h.engine.process_captured_touchpad(
        captured_sample(42, MOTION_ACTION_DOWN, 0, 170, &cap_pt, 0),
        &mut h.pkts,
    );
    h.frame(MOTION_ACTION_DOWN, 180, &[(500.0, 1000.0)], 0);
    h.pkts.clear();
    h.engine.set_tablet_config(
        TabletConfig {
            mode: TabletMode::PenOnly,
            ..TabletConfig::default()
        },
        190,
        &mut h.pkts,
        &mut h.ui,
    );
    assert!(has_evdev(&h, DEV_TOUCHPAD, ABS_MT_SLOT, 1));
    assert!(has_evdev(&h, DEV_TOUCHPAD, ABS_MT_TOOL_TYPE, MT_TOOL_PALM));
    assert!(!has_evdev(&h, DEV_TOUCHPAD, BTN_TOUCH, 0));
}

#[test]
fn captured_touchpad_resolution_zero_negative_min_and_missing_range_fallbacks() {
    let mut h = Harness::new(TouchMode::Multitouch);
    h.engine.set_pointer_capture_active(true, 100, &mut h.pkts);

    // resolution == 0.0 and negative min [-1000, 1000] -> fallback 100x65 mm centered at 0.
    h.engine
        .register_motion_range(10, MotionAxis::X, -1000.0, 1000.0, 0.0);
    h.engine
        .register_motion_range(10, MotionAxis::Y, -650.0, 650.0, 0.0);
    h.pkts.clear();
    let center = [TouchPoint {
        id: 0,
        x: 0.0,
        y: 0.0,
    }];
    h.engine.process_captured_touchpad(
        captured_sample(10, MOTION_ACTION_DOWN, 0, 110, &center, 0),
        &mut h.pkts,
    );
    assert_eq!(find_pad_abs(&h, ABS_MT_POSITION_X), 20_000);
    assert_eq!(find_pad_abs(&h, ABS_MT_POSITION_Y), 20_000);

    // Moving to min (-1000, -650) shifts by (-50 mm, -32.5 mm) -> (15000, 16750).
    h.pkts.clear();
    let min_corner = [TouchPoint {
        id: 0,
        x: -1000.0,
        y: -650.0,
    }];
    h.engine.process_captured_touchpad(
        captured_sample(10, MOTION_ACTION_MOVE, 0, 120, &min_corner, 0),
        &mut h.pkts,
    );
    assert_eq!(find_pad_abs(&h, ABS_MT_POSITION_X), 15_000);
    assert_eq!(find_pad_abs(&h, ABS_MT_POSITION_Y), 16_750);

    // Unregistered device_id uses default 1000-unit span over 100x65 mm.
    h.pkts.clear();
    let mid_default = [TouchPoint {
        id: 0,
        x: 500.0,
        y: 500.0,
    }];
    h.engine.process_captured_touchpad(
        captured_sample(99, MOTION_ACTION_DOWN, 0, 130, &mid_default, 0),
        &mut h.pkts,
    );
    assert_eq!(find_pad_abs(&h, ABS_MT_POSITION_X), 20_000);
    assert_eq!(find_pad_abs(&h, ABS_MT_POSITION_Y), 20_000);
}

#[test]
fn captured_clickpad_clickfinger_symmetry_releases_matching_button() {
    let mut h = Harness::new(TouchMode::Multitouch);
    h.engine.set_pointer_capture_active(true, 100, &mut h.pkts);

    let pts = [
        TouchPoint {
            id: 0,
            x: 300.0,
            y: 300.0,
        },
        TouchPoint {
            id: 1,
            x: 500.0,
            y: 300.0,
        },
        TouchPoint {
            id: 2,
            x: 700.0,
            y: 300.0,
        },
    ];
    h.engine.process_captured_touchpad(
        captured_sample(42, MOTION_ACTION_DOWN, 0, 110, &pts[..1], 0),
        &mut h.pkts,
    );
    h.engine.process_captured_touchpad(
        captured_sample(42, MOTION_ACTION_POINTER_DOWN, 1, 120, &pts[..2], 0),
        &mut h.pkts,
    );
    h.pkts.clear();
    h.engine.process_captured_touchpad(
        captured_sample(
            42,
            MOTION_ACTION_BUTTON_PRESS,
            0,
            130,
            &pts[..2],
            BUTTON_PRIMARY,
        ),
        &mut h.pkts,
    );
    assert!(has_evdev(&h, DEV_REL_MOUSE, BTN_RIGHT, 1));

    // Lift one finger while button stays pressed; release MUST still emit BTN_RIGHT=0.
    h.engine.process_captured_touchpad(
        captured_sample(
            42,
            MOTION_ACTION_POINTER_UP,
            1,
            140,
            &pts[..2],
            BUTTON_PRIMARY,
        ),
        &mut h.pkts,
    );
    h.pkts.clear();
    h.engine.process_captured_touchpad(
        captured_sample(42, MOTION_ACTION_BUTTON_RELEASE, 0, 150, &pts[..1], 0),
        &mut h.pkts,
    );
    assert!(has_evdev(&h, DEV_REL_MOUSE, BTN_RIGHT, 0));

    // 3 fingers + BUTTON_PRIMARY -> BTN_MIDDLE, cancel releases BTN_MIDDLE=0 + MT_TOOL_PALM.
    h.engine.process_captured_touchpad(
        captured_sample(42, MOTION_ACTION_POINTER_DOWN, 1, 160, &pts[..2], 0),
        &mut h.pkts,
    );
    h.engine.process_captured_touchpad(
        captured_sample(42, MOTION_ACTION_POINTER_DOWN, 2, 170, &pts, BUTTON_PRIMARY),
        &mut h.pkts,
    );
    assert!(has_evdev(&h, DEV_REL_MOUSE, BTN_MIDDLE, 1));
    h.pkts.clear();
    h.engine.process_captured_touchpad(
        captured_sample(42, MOTION_ACTION_CANCEL, 0, 180, &[], BUTTON_PRIMARY),
        &mut h.pkts,
    );
    assert!(has_evdev(&h, DEV_REL_MOUSE, BTN_MIDDLE, 0));
    assert!(has_evdev(&h, DEV_TOUCHPAD, ABS_MT_TOOL_TYPE, MT_TOOL_PALM));
}

#[test]
fn captured_clickpad_secondary_and_tertiary_buttons_passthrough() {
    let mut h = Harness::new(TouchMode::Multitouch);
    h.engine.set_pointer_capture_active(true, 100, &mut h.pkts);
    h.pkts.clear();

    h.engine.process_captured_touchpad(
        captured_sample(
            42,
            MOTION_ACTION_BUTTON_PRESS,
            0,
            200,
            &[],
            BUTTON_SECONDARY | BUTTON_TERTIARY,
        ),
        &mut h.pkts,
    );
    assert!(has_evdev(&h, DEV_REL_MOUSE, BTN_RIGHT, 1));
    assert!(has_evdev(&h, DEV_REL_MOUSE, BTN_MIDDLE, 1));

    h.pkts.clear();
    h.engine.process_captured_touchpad(
        captured_sample(42, MOTION_ACTION_BUTTON_RELEASE, 0, 210, &[], 0),
        &mut h.pkts,
    );
    assert!(has_evdev(&h, DEV_REL_MOUSE, BTN_RIGHT, 0));
    assert!(has_evdev(&h, DEV_REL_MOUSE, BTN_MIDDLE, 0));
}
