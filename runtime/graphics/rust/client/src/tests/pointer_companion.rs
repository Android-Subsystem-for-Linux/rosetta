use super::Harness;
use crate::evdev::{
    ABS_MT_SLOT, ABS_MT_TOOL_TYPE, ABS_MT_TRACKING_ID, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT,
    DEV_KEYBOARD, DEV_REL_MOUSE, DEV_TOUCH, EV_KEY, EV_REL, KEY_LEFTCTRL, MT_TOOL_PALM,
    REL_WHEEL_HI_RES, REL_X,
};
use crate::gesture::sanitize_physical_dpi;
use crate::pointer::curve::{CursorKinematics, EMA_IDLE_RESET_MS, two_knee_hermite_accel};
use crate::pointer::multi_finger::SCROLL_PROMOTE_TO_PINCH_MS;
use crate::types::{
    DisplayInputEvent, EdgeInsets, KEY_ACTION_DOWN, KEY_ACTION_UP, MOTION_ACTION_DOWN,
    MOTION_ACTION_MOVE, MOTION_ACTION_POINTER_DOWN, MOTION_ACTION_POINTER_UP, MOTION_ACTION_UP,
    SurfaceEdges, TouchMode, TouchpadConfig,
};

#[test]
fn physical_dpi_sanitization_rejects_bogus_and_asymmetric_values() {
    assert_eq!(sanitize_physical_dpi(420.0, 425.0, 2.75), (420.0, 425.0));
    assert_eq!(sanitize_physical_dpi(f32::NAN, 400.0, 2.0), (320.0, 320.0));
    assert_eq!(sanitize_physical_dpi(10.0, 400.0, 2.0), (320.0, 320.0));
    assert_eq!(sanitize_physical_dpi(900.0, 400.0, 2.0), (320.0, 320.0));
    assert_eq!(sanitize_physical_dpi(200.0, 400.0, 2.5), (400.0, 400.0));
}

#[test]
fn ema_velocity_guards_nonpositive_dt_and_resets_after_idle_with_hermite_curve() {
    assert_eq!(two_knee_hermite_accel(f32::NAN), 0.70);
    assert_eq!(two_knee_hermite_accel(-5.0), 0.70);
    assert_eq!(two_knee_hermite_accel(15.0), 0.70);
    assert!((two_knee_hermite_accel(65.0) - 1.45).abs() < 1e-4);
    assert!((two_knee_hermite_accel(220.0) - 3.00).abs() < 1e-4);
    assert!(two_knee_hermite_accel(40.0) > 0.70 && two_knee_hermite_accel(40.0) < 1.45);
    assert!(two_knee_hermite_accel(140.0) > 1.45 && two_knee_hermite_accel(140.0) < 3.00);

    let mut kin = CursorKinematics::new();
    kin.anchor_time(100);
    let (rx0, ry0) = kin.step_mm(1.0, 0.0, 100, 1.0, 1.0);
    assert!(rx0 > 0 && ry0 == 0 && kin.ema_speed_mm_s().is_finite());
    let (rx_neg, _) = kin.step_mm(1.0, 0.0, 95, 1.0, 1.0);
    assert!(rx_neg > 0 && kin.ema_speed_mm_s().is_finite());

    let mut t = 110;
    for _ in 0..8 {
        kin.step_mm(2.0, 0.0, t, 1.0, 1.0);
        t += 10;
    }
    assert!(kin.ema_speed_mm_s() > 120.0);
    kin.step_mm(0.5, 0.0, t + EMA_IDLE_RESET_MS, 1.0, 1.0);
    assert_eq!(kin.ema_speed_mm_s(), 0.0);

    kin.reset_all();
    kin.anchor_time(500);
    let mut total = 0;
    for i in 1..=20 {
        let (dx, _) = kin.step_mm(0.05, 0.0, 500 + i * 16, 1.0, 1.0);
        total += dx;
    }
    assert!(
        total >= 6,
        "expected accumulated subpixels >= 6, got {total}"
    );
}

#[test]
fn physical_mm_deadzone_scales_with_xdpi_ydpi() {
    // At 508 dpi (20 px/mm), 1.6 mm deadzone is 32 px: a 25 px move (1.25 mm) stays a tap.
    let mut h = Harness::new(TouchMode::Touchpad);
    h.engine
        .set_view_metrics(1080, 2400, 3.0, 508.0, 508.0, &mut h.ui);
    h.pkts.clear();

    h.frame(MOTION_ACTION_DOWN, 100, &[(500.0, 500.0)], 0);
    h.frame(MOTION_ACTION_MOVE, 130, &[(525.0, 500.0)], 0);
    assert!(h.pkts.evdev.is_empty());
    h.frame(MOTION_ACTION_UP, 160, &[(525.0, 500.0)], 0);
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_REL_MOUSE && e.code == BTN_LEFT && e.value == 1)
    );
}

#[test]
fn companion_mode_resets_zoom_and_disables_long_press() {
    let mut h = Harness::new(TouchMode::TouchPointer);
    h.engine.set_viewport_zoom(2.5, &mut h.ui);
    assert!(h.engine.viewport().zoom > 2.0);
    h.pkts.clear();
    h.ui.clear();

    h.engine
        .set_companion_mode(true, 100, &mut h.pkts, &mut h.ui);
    assert_eq!(h.engine.viewport().zoom, 1.0);
    h.engine.set_viewport_zoom(2.0, &mut h.ui);
    assert_eq!(h.engine.viewport().zoom, 1.0);

    h.pkts.clear();
    h.frame(MOTION_ACTION_DOWN, 200, &[(400.0, 600.0)], 0);
    assert_eq!(h.engine.next_deadline_ms(), None);
    h.engine.on_timer(700, &mut h.pkts, &mut h.ui);
    assert!(h.pkts.evdev.is_empty());
    h.frame(MOTION_ACTION_UP, 720, &[(400.0, 600.0)], 0);
}

#[test]
fn companion_three_finger_tap_and_drag_modes() {
    let mut h = Harness::new(TouchMode::Touchpad);
    h.engine
        .set_companion_mode(true, 100, &mut h.pkts, &mut h.ui);
    h.pkts.clear();
    h.ui.clear();

    // 3-finger tap emits BTN_MIDDLE without triggering ThreeFingerTap UI event.
    h.frame(MOTION_ACTION_DOWN, 900, &[(200.0, 500.0)], 0);
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        905,
        &[(200.0, 500.0), (400.0, 500.0)],
        1,
    );
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        910,
        &[(200.0, 500.0), (400.0, 500.0), (600.0, 500.0)],
        2,
    );
    h.frame(
        MOTION_ACTION_POINTER_UP,
        950,
        &[(200.0, 500.0), (400.0, 500.0), (600.0, 500.0)],
        2,
    );
    h.frame(
        MOTION_ACTION_POINTER_UP,
        960,
        &[(200.0, 500.0), (400.0, 500.0)],
        1,
    );
    h.frame(MOTION_ACTION_UP, 970, &[(200.0, 500.0)], 0);
    assert!(!h.ui.ui.contains(&DisplayInputEvent::ThreeFingerTap));
    let mid_clicks: Vec<i32> = h
        .pkts
        .evdev
        .iter()
        .filter(|e| e.dev_idx == DEV_REL_MOUSE && e.ev_type == EV_KEY && e.code == BTN_MIDDLE)
        .map(|e| e.value)
        .collect();
    assert_eq!(mid_clicks, vec![1, 0]);

    // Default 3-finger drag drains silently.
    h.pkts.clear();
    h.frame(MOTION_ACTION_DOWN, 1100, &[(200.0, 500.0)], 0);
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        1105,
        &[(200.0, 500.0), (400.0, 500.0)],
        1,
    );
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        1110,
        &[(200.0, 500.0), (400.0, 500.0), (600.0, 500.0)],
        2,
    );
    h.frame(
        MOTION_ACTION_MOVE,
        1140,
        &[(320.0, 500.0), (520.0, 500.0), (720.0, 500.0)],
        0,
    );
    h.frame(MOTION_ACTION_UP, 1170, &[(320.0, 500.0)], 0);
    assert!(h.pkts.evdev.is_empty());

    // Configured 3-finger middle-drag emits BTN_MIDDLE=1 + REL_X + BTN_MIDDLE=0.
    h.engine.set_touchpad_config(TouchpadConfig {
        sensitivity: 1.0,
        natural_scroll: true,
        three_finger_middle_drag: true,
    });
    h.pkts.clear();
    h.frame(MOTION_ACTION_DOWN, 1300, &[(200.0, 500.0)], 0);
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        1305,
        &[(200.0, 500.0), (400.0, 500.0)],
        1,
    );
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        1310,
        &[(200.0, 500.0), (400.0, 500.0), (600.0, 500.0)],
        2,
    );
    h.frame(
        MOTION_ACTION_MOVE,
        1330,
        &[(240.0, 500.0), (440.0, 500.0), (640.0, 500.0)],
        0,
    );
    h.frame(
        MOTION_ACTION_MOVE,
        1350,
        &[(310.0, 500.0), (510.0, 500.0), (710.0, 500.0)],
        0,
    );
    h.frame(MOTION_ACTION_UP, 1380, &[(310.0, 500.0)], 0);
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.code == BTN_MIDDLE && e.value == 1)
    );
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.ev_type == EV_REL && e.code == REL_X)
    );
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.code == BTN_MIDDLE && e.value == 0)
    );
}

#[test]
fn companion_scroll_promotes_to_pinch_within_260ms_only() {
    let mut h = Harness::new(TouchMode::Touchpad);
    h.engine
        .set_companion_mode(true, 100, &mut h.pkts, &mut h.ui);
    h.pkts.clear();

    // Enter TwoScrolling, then diverge span within 260 ms -> promotes to TwoZooming.
    h.frame(MOTION_ACTION_DOWN, 100, &[(400.0, 800.0)], 0);
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        110,
        &[(400.0, 800.0), (600.0, 800.0)],
        1,
    );
    h.frame(
        MOTION_ACTION_MOVE,
        130,
        &[(400.0, 760.0), (600.0, 760.0)],
        0,
    );
    h.frame(
        MOTION_ACTION_MOVE,
        200,
        &[(340.0, 760.0), (660.0, 760.0)],
        0,
    );
    h.frame(
        MOTION_ACTION_MOVE,
        220,
        &[(240.0, 760.0), (760.0, 760.0)],
        0,
    );
    assert_eq!(h.engine.viewport().zoom, 1.0);
    h.frame(
        MOTION_ACTION_POINTER_UP,
        240,
        &[(240.0, 760.0), (760.0, 760.0)],
        1,
    );
    h.frame(MOTION_ACTION_UP, 260, &[(240.0, 760.0)], 0);

    let ctrl_down = h
        .pkts
        .evdev
        .iter()
        .position(|e| e.dev_idx == DEV_KEYBOARD && e.code == KEY_LEFTCTRL && e.value == 1)
        .expect("KEY_LEFTCTRL press");
    let wheel = h
        .pkts
        .evdev
        .iter()
        .position(|e| e.dev_idx == DEV_REL_MOUSE && e.code == REL_WHEEL_HI_RES && e.value > 0)
        .expect("positive wheel");
    let ctrl_up = h
        .pkts
        .evdev
        .iter()
        .position(|e| e.dev_idx == DEV_KEYBOARD && e.code == KEY_LEFTCTRL && e.value == 0)
        .expect("KEY_LEFTCTRL release");
    assert!(ctrl_down < wheel && wheel < ctrl_up);

    // Diverging after > 260 ms stays in scroll without pressing Ctrl.
    h.pkts.clear();
    h.frame(MOTION_ACTION_DOWN, 500, &[(400.0, 800.0)], 0);
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        510,
        &[(400.0, 800.0), (600.0, 800.0)],
        1,
    );
    h.frame(
        MOTION_ACTION_MOVE,
        530,
        &[(400.0, 760.0), (600.0, 760.0)],
        0,
    );
    h.frame(
        MOTION_ACTION_MOVE,
        530 + SCROLL_PROMOTE_TO_PINCH_MS + 40,
        &[(280.0, 760.0), (720.0, 760.0)],
        0,
    );
    h.frame(MOTION_ACTION_UP, 900, &[(280.0, 760.0)], 0);
    assert!(
        !h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_KEYBOARD && e.code == KEY_LEFTCTRL)
    );
}

#[test]
fn pinch_ctrl_respects_user_ctrl_and_clears_on_release_all() {
    let mut h = Harness::new(TouchMode::Touchpad);
    h.engine
        .set_companion_mode(true, 100, &mut h.pkts, &mut h.ui);

    // Held physical Ctrl must neither be double-pressed nor released by pinch exit.
    h.engine.process_key(
        KEY_ACTION_DOWN,
        KEY_LEFTCTRL as i32,
        0,
        0,
        100,
        &mut h.pkts,
        &mut h.ui,
    );
    h.pkts.clear();
    h.frame(MOTION_ACTION_DOWN, 120, &[(400.0, 800.0)], 0);
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        130,
        &[(400.0, 800.0), (600.0, 800.0)],
        1,
    );
    h.frame(
        MOTION_ACTION_MOVE,
        150,
        &[(320.0, 800.0), (680.0, 800.0)],
        0,
    );
    h.frame(
        MOTION_ACTION_MOVE,
        170,
        &[(240.0, 800.0), (760.0, 800.0)],
        0,
    );
    h.frame(MOTION_ACTION_UP, 190, &[(240.0, 800.0)], 0);
    assert!(
        !h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_KEYBOARD && e.code == KEY_LEFTCTRL)
    );
    h.engine.process_key(
        KEY_ACTION_UP,
        KEY_LEFTCTRL as i32,
        0,
        0,
        200,
        &mut h.pkts,
        &mut h.ui,
    );

    // release_all mid-pinch releases gesture-scoped KEY_LEFTCTRL exactly once.
    h.pkts.clear();
    h.frame(MOTION_ACTION_DOWN, 300, &[(400.0, 800.0)], 0);
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        310,
        &[(400.0, 800.0), (600.0, 800.0)],
        1,
    );
    h.frame(
        MOTION_ACTION_MOVE,
        330,
        &[(300.0, 800.0), (700.0, 800.0)],
        0,
    );
    h.pkts.clear();
    h.engine.release_all(350, &mut h.pkts, &mut h.ui);
    let ctrl_up_count = h
        .pkts
        .evdev
        .iter()
        .filter(|e| e.dev_idx == DEV_KEYBOARD && e.code == KEY_LEFTCTRL && e.value == 0)
        .count();
    assert_eq!(ctrl_up_count, 1);
}

#[test]
fn api33_flag_canceled_cancels_single_pointer_in_multitouch_and_suppresses_taps() {
    let mut mt = Harness::new(TouchMode::Multitouch);
    mt.frame(MOTION_ACTION_DOWN, 100, &[(200.0, 400.0)], 0);
    mt.frame(
        MOTION_ACTION_POINTER_DOWN,
        110,
        &[(200.0, 400.0), (700.0, 400.0)],
        1,
    );
    mt.pkts.clear();
    mt.frame_with_cancel(
        MOTION_ACTION_POINTER_UP,
        120,
        &[(200.0, 400.0), (700.0, 400.0)],
        1,
        true,
    );
    let slot_events: Vec<(u16, i32)> = mt
        .pkts
        .evdev
        .iter()
        .filter(|e| e.dev_idx == DEV_TOUCH)
        .map(|e| (e.code, e.value))
        .collect();
    assert_eq!(
        slot_events,
        vec![
            (ABS_MT_SLOT, 1),
            (ABS_MT_TOOL_TYPE, MT_TOOL_PALM),
            (ABS_MT_TRACKING_ID, -1),
        ]
    );
    mt.pkts.clear();
    mt.frame(MOTION_ACTION_MOVE, 140, &[(250.0, 420.0)], 0);
    assert!(
        mt.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_TOUCH && e.code == ABS_MT_SLOT && e.value == 0)
    );

    // Pointer ACTION_UP / POINTER_UP with FLAG_CANCELED suppresses taps.
    let mut pad = Harness::new(TouchMode::Touchpad);
    pad.frame(MOTION_ACTION_DOWN, 100, &[(400.0, 400.0)], 0);
    pad.frame_with_cancel(MOTION_ACTION_UP, 140, &[(402.0, 400.0)], 0, true);
    assert!(pad.pkts.evdev.is_empty());

    pad.frame(MOTION_ACTION_DOWN, 300, &[(400.0, 400.0)], 0);
    pad.frame(
        MOTION_ACTION_POINTER_DOWN,
        310,
        &[(400.0, 400.0), (600.0, 400.0)],
        1,
    );
    pad.frame_with_cancel(
        MOTION_ACTION_POINTER_UP,
        330,
        &[(400.0, 400.0), (600.0, 400.0)],
        1,
        true,
    );
    pad.frame(MOTION_ACTION_UP, 350, &[(400.0, 400.0)], 0);
    assert!(
        !pad.pkts
            .evdev
            .iter()
            .any(|e| e.code == BTN_RIGHT && e.value == 1)
    );

    // EdgeGuard ACTION_UP with FLAG_CANCELED drops held edge touch silently.
    let mut eg = Harness::new(TouchMode::Multitouch);
    eg.engine.set_surface_edges(SurfaceEdges {
        cutout: EdgeInsets::default(),
        gestures: EdgeInsets {
            top: 0,
            bottom: 60,
            left: 0,
            right: 0,
        },
    });
    eg.frame(MOTION_ACTION_DOWN, 100, &[(500.0, 1990.0)], 0);
    eg.frame_with_cancel(MOTION_ACTION_UP, 140, &[(500.0, 1990.0)], 0, true);
    assert!(eg.pkts.evdev.is_empty());
}
