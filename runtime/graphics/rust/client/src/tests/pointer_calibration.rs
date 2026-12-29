use super::Harness;
use crate::evdev::{
    ABS_MT_SLOT, ABS_MT_TOOL_TYPE, ABS_MT_TRACKING_ID, BTN_LEFT, BTN_RIGHT, DEV_REL_MOUSE,
    DEV_TOUCH, MT_TOOL_PALM,
};
use crate::gesture::sanitize_physical_dpi;
use crate::pointer::curve::{CursorKinematics, EMA_IDLE_RESET_MS, two_knee_hermite_accel};
use crate::types::{
    EdgeInsets, MOTION_ACTION_DOWN, MOTION_ACTION_MOVE, MOTION_ACTION_POINTER_DOWN,
    MOTION_ACTION_POINTER_UP, MOTION_ACTION_UP, SurfaceEdges, TouchMode,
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
}

#[test]
fn api33_flag_canceled_drops_held_edge_guard_touch() {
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
