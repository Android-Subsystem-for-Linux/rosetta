use super::{DecodedEvdev, Harness};
use crate::evdev::{
    ABS_MAX, ABS_MT_TRACKING_ID, ABS_X, ABS_Y, BTN_LEFT, BTN_RIGHT, BTN_TOUCH, DEV_ABS_MOUSE,
    DEV_KEYBOARD, DEV_REL_MOUSE, DEV_TOUCH, EV_ABS, EV_KEY, EV_REL, KEY_LEFTALT, KEY_LEFTMETA,
    KEY_LEFTSHIFT, KEY_TAB, REL_WHEEL_HI_RES, REL_X,
};
use crate::types::{
    DisplayInputEvent, GestureFeedback, MOTION_ACTION_CANCEL, MOTION_ACTION_DOWN,
    MOTION_ACTION_MOVE, MOTION_ACTION_POINTER_DOWN, MOTION_ACTION_POINTER_UP, MOTION_ACTION_UP,
    TouchMode,
};

#[test]
fn default_multitouch_emits_type_b_and_single_touch_fallback() {
    let mut h = Harness::new(TouchMode::Multitouch);
    assert_eq!(h.engine.touch_mode(), TouchMode::Multitouch);

    h.frame(MOTION_ACTION_DOWN, 100, &[(500.0, 1000.0)], 0);
    assert!(h.pkts.evdev.iter().all(|e| e.dev_idx == DEV_TOUCH));
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.code == ABS_MT_TRACKING_ID && e.value > 0)
    );
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.code == BTN_TOUCH && e.value == 1)
    );
    assert!(h.pkts.evdev.iter().any(|e| e.code == ABS_X));
    assert!(h.pkts.evdev.iter().any(|e| e.code == ABS_Y));

    h.pkts.clear();
    h.frame(MOTION_ACTION_CANCEL, 120, &[], 0);
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.code == ABS_MT_TRACKING_ID && e.value == -1)
    );
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.code == BTN_TOUCH && e.value == 0)
    );
}

#[test]
fn multitouch_one_shot_right_click_disarms_and_suppresses_touch() {
    let mut h = Harness::new(TouchMode::Multitouch);
    h.engine.set_one_shot_right_click(true, &mut h.ui);
    assert!(h.engine.is_one_shot_right_click_armed());
    h.ui.clear();

    h.frame(MOTION_ACTION_DOWN, 100, &[(500.0, 1000.0)], 0);
    assert!(!h.engine.is_one_shot_right_click_armed());
    assert!(h.pkts.evdev.iter().all(|e| e.dev_idx == DEV_ABS_MOUSE));
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.code == BTN_RIGHT && e.value == 1)
    );
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.code == BTN_RIGHT && e.value == 0)
    );
    assert!(
        h.ui.ui
            .contains(&DisplayInputEvent::OneShotRightClickChanged { armed: false })
    );

    // Move + Up while suppressed emits nothing.
    h.pkts.clear();
    h.frame(MOTION_ACTION_MOVE, 120, &[(510.0, 1010.0)], 0);
    h.frame(MOTION_ACTION_UP, 140, &[(510.0, 1010.0)], 0);
    assert!(h.pkts.evdev.is_empty());

    // Subsequent touch works normally as multitouch.
    h.frame(MOTION_ACTION_DOWN, 200, &[(200.0, 400.0)], 0);
    assert!(h.pkts.evdev.iter().all(|e| e.dev_idx == DEV_TOUCH));
}

#[test]
fn multitouch_three_finger_tap_and_swipes_trigger_shortcuts() {
    let mut h = Harness::new(TouchMode::Multitouch);

    // 3-finger tap -> ThreeFingerTap (cancels initial touch slots first).
    h.frame(MOTION_ACTION_DOWN, 100, &[(200.0, 500.0)], 0);
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        110,
        &[(200.0, 500.0), (400.0, 500.0)],
        1,
    );
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        120,
        &[(200.0, 500.0), (400.0, 500.0), (600.0, 500.0)],
        2,
    );
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_TOUCH && e.code == BTN_TOUCH && e.value == 0)
    );
    h.frame(
        MOTION_ACTION_POINTER_UP,
        160,
        &[(200.0, 500.0), (400.0, 500.0), (600.0, 500.0)],
        2,
    );
    h.frame(
        MOTION_ACTION_POINTER_UP,
        170,
        &[(200.0, 500.0), (400.0, 500.0)],
        1,
    );
    h.frame(MOTION_ACTION_UP, 180, &[(200.0, 500.0)], 0);
    assert!(h.ui.ui.contains(&DisplayInputEvent::ThreeFingerTap));

    // 3-finger swipe up -> KEY_LEFTMETA (Overview).
    h.pkts.clear();
    h.ui.clear();
    h.frame(MOTION_ACTION_DOWN, 300, &[(200.0, 1000.0)], 0);
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        305,
        &[(200.0, 1000.0), (400.0, 1000.0)],
        1,
    );
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        310,
        &[(200.0, 1000.0), (400.0, 1000.0), (600.0, 1000.0)],
        2,
    );
    h.pkts.clear();
    h.frame(
        MOTION_ACTION_MOVE,
        350,
        &[(200.0, 880.0), (400.0, 880.0), (600.0, 880.0)],
        0,
    );
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_KEYBOARD && e.code == KEY_LEFTMETA && e.value == 1)
    );
    assert!(h.ui.ui.contains(&DisplayInputEvent::GestureFeedback {
        feedback: GestureFeedback::ThreeFingerAction,
    }));
    h.frame(MOTION_ACTION_UP, 380, &[(200.0, 880.0)], 0);

    // 3-finger swipe right -> Alt+Tab.
    h.pkts.clear();
    h.frame(MOTION_ACTION_DOWN, 500, &[(200.0, 1000.0)], 0);
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        505,
        &[(200.0, 1000.0), (300.0, 1000.0)],
        1,
    );
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        510,
        &[(200.0, 1000.0), (300.0, 1000.0), (400.0, 1000.0)],
        2,
    );
    h.pkts.clear();
    h.frame(
        MOTION_ACTION_MOVE,
        550,
        &[(320.0, 1000.0), (420.0, 1000.0), (520.0, 1000.0)],
        0,
    );
    let kbd_codes: Vec<(u16, i32)> = h
        .pkts
        .evdev
        .iter()
        .filter(|e| e.dev_idx == DEV_KEYBOARD)
        .map(|e| (e.code, e.value))
        .collect();
    assert_eq!(
        kbd_codes,
        vec![
            (KEY_LEFTALT, 1),
            (KEY_TAB, 1),
            (KEY_TAB, 0),
            (KEY_LEFTALT, 0),
        ]
    );
    h.frame(MOTION_ACTION_UP, 580, &[(320.0, 1000.0)], 0);

    // 3-finger swipe left -> Alt+Shift+Tab.
    h.pkts.clear();
    h.frame(MOTION_ACTION_DOWN, 700, &[(400.0, 1000.0)], 0);
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        705,
        &[(400.0, 1000.0), (500.0, 1000.0)],
        1,
    );
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        710,
        &[(400.0, 1000.0), (500.0, 1000.0), (600.0, 1000.0)],
        2,
    );
    h.pkts.clear();
    h.frame(
        MOTION_ACTION_MOVE,
        750,
        &[(280.0, 1000.0), (380.0, 1000.0), (480.0, 1000.0)],
        0,
    );
    let left_codes: Vec<(u16, i32)> = h
        .pkts
        .evdev
        .iter()
        .filter(|e| e.dev_idx == DEV_KEYBOARD)
        .map(|e| (e.code, e.value))
        .collect();
    assert_eq!(
        left_codes,
        vec![
            (KEY_LEFTALT, 1),
            (KEY_LEFTSHIFT, 1),
            (KEY_TAB, 1),
            (KEY_TAB, 0),
            (KEY_LEFTSHIFT, 0),
            (KEY_LEFTALT, 0),
        ]
    );
}

#[test]
fn multitouch_long_press_default_off_and_optional_on() {
    let mut h = Harness::new(TouchMode::Multitouch);
    h.frame(MOTION_ACTION_DOWN, 100, &[(400.0, 600.0)], 0);
    assert_eq!(h.engine.next_deadline_ms(), None);

    h.frame(MOTION_ACTION_UP, 150, &[(400.0, 600.0)], 0);
    h.engine.set_multitouch_long_press(true, &mut h.ui);
    h.pkts.clear();
    h.ui.clear();

    h.frame(MOTION_ACTION_DOWN, 200, &[(400.0, 600.0)], 0);
    let deadline = h
        .engine
        .next_deadline_ms()
        .expect("expected 450ms deadline");
    assert_eq!(deadline, 650);
    h.pkts.clear();
    h.engine.on_timer(650, &mut h.pkts, &mut h.ui);
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_TOUCH && e.code == BTN_TOUCH && e.value == 0)
    );
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_ABS_MOUSE && e.code == BTN_RIGHT && e.value == 1)
    );
}

#[test]
fn touchpad_tap_freezes_cursor_and_emits_left_click() {
    let mut h = Harness::new(TouchMode::Touchpad);
    h.frame(MOTION_ACTION_DOWN, 100, &[(500.0, 500.0)], 0);
    h.frame(MOTION_ACTION_MOVE, 130, &[(512.0, 506.0)], 0);
    assert!(h.pkts.evdev.is_empty());
    h.frame(MOTION_ACTION_UP, 160, &[(512.0, 506.0)], 0);
    assert_eq!(
        h.pkts.evdev,
        vec![
            DecodedEvdev {
                dev_idx: DEV_REL_MOUSE,
                ev_type: EV_KEY,
                code: BTN_LEFT,
                value: 1,
            },
            DecodedEvdev {
                dev_idx: DEV_REL_MOUSE,
                ev_type: EV_KEY,
                code: BTN_LEFT,
                value: 0,
            },
        ]
    );
}

#[test]
fn touchpad_sub_pixel_drag_accumulates_motion() {
    let mut h = Harness::new(TouchMode::Touchpad);
    h.frame(MOTION_ACTION_DOWN, 100, &[(100.0, 100.0)], 0);
    h.frame(MOTION_ACTION_MOVE, 120, &[(130.0, 100.0)], 0);
    h.pkts.clear();
    let mut x = 130.0f32;
    let mut t = 140i64;
    for _ in 0..8 {
        x += 0.5;
        t += 20;
        h.frame(MOTION_ACTION_MOVE, t, &[(x, 100.0)], 0);
    }
    let total_rel_x: i32 = h
        .pkts
        .evdev
        .iter()
        .filter(|e| e.dev_idx == DEV_REL_MOUSE && e.ev_type == EV_REL && e.code == REL_X)
        .map(|e| e.value)
        .sum();
    assert!(total_rel_x >= 2, "expected >= 2, got {total_rel_x}");
}

#[test]
fn two_finger_scroll_locks_until_all_up_and_two_finger_tap_right_clicks() {
    let mut h = Harness::new(TouchMode::Touchpad);
    h.frame(MOTION_ACTION_DOWN, 100, &[(400.0, 800.0)], 0);
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        110,
        &[(400.0, 800.0), (600.0, 800.0)],
        1,
    );
    h.frame(
        MOTION_ACTION_MOVE,
        140,
        &[(400.0, 760.0), (600.0, 760.0)],
        0,
    );
    h.frame(
        MOTION_ACTION_MOVE,
        170,
        &[(400.0, 700.0), (600.0, 700.0)],
        0,
    );
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_REL_MOUSE && e.code == REL_WHEEL_HI_RES)
    );

    h.pkts.clear();
    h.frame(
        MOTION_ACTION_POINTER_UP,
        190,
        &[(400.0, 700.0), (600.0, 700.0)],
        1,
    );
    h.frame(MOTION_ACTION_MOVE, 210, &[(460.0, 740.0)], 0);
    h.frame(MOTION_ACTION_UP, 230, &[(460.0, 740.0)], 0);
    assert!(h.pkts.evdev.is_empty());

    // Two-finger tap -> right click.
    h.frame(MOTION_ACTION_DOWN, 400, &[(400.0, 800.0)], 0);
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        420,
        &[(400.0, 800.0), (520.0, 800.0)],
        1,
    );
    h.frame(
        MOTION_ACTION_POINTER_UP,
        460,
        &[(400.0, 800.0), (520.0, 800.0)],
        1,
    );
    h.frame(MOTION_ACTION_UP, 480, &[(400.0, 800.0)], 0);
    assert_eq!(h.pkts.evdev.len(), 2);
    assert_eq!(h.pkts.evdev[0].code, BTN_RIGHT);

    // Long-press right-click via deadline timer.
    h.pkts.clear();
    h.frame(MOTION_ACTION_DOWN, 600, &[(300.0, 300.0)], 0);
    let dl = h.engine.next_deadline_ms().expect("long press deadline");
    h.engine.on_timer(dl, &mut h.pkts, &mut h.ui);
    assert_eq!(h.pkts.evdev.len(), 2);
    assert_eq!(h.pkts.evdev[0].code, BTN_RIGHT);
}

#[test]
fn pinch_zoom_and_touch_pointer_mapping() {
    let mut h = Harness::new(TouchMode::TouchPointer);
    h.frame(MOTION_ACTION_DOWN, 100, &[(400.0, 1000.0)], 0);
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        110,
        &[(400.0, 1000.0), (600.0, 1000.0)],
        1,
    );
    h.frame(
        MOTION_ACTION_MOVE,
        130,
        &[(380.0, 1000.0), (620.0, 1000.0)],
        0,
    );
    h.frame(
        MOTION_ACTION_MOVE,
        160,
        &[(260.0, 1000.0), (740.0, 1000.0)],
        0,
    );
    h.frame(
        MOTION_ACTION_POINTER_UP,
        180,
        &[(260.0, 1000.0), (740.0, 1000.0)],
        1,
    );
    h.frame(MOTION_ACTION_UP, 200, &[(260.0, 1000.0)], 0);

    let vp = h.engine.viewport();
    assert!(vp.zoom >= 1.9, "expected zoom >= 1.9, got {}", vp.zoom);
    assert!((0.20..=0.30).contains(&vp.pan_x), "pan_x = {}", vp.pan_x);

    h.pkts.clear();
    h.frame(MOTION_ACTION_DOWN, 400, &[(0.0, 0.0)], 0);
    h.frame(MOTION_ACTION_UP, 450, &[(0.0, 0.0)], 0);
    let abs_x = h
        .pkts
        .evdev
        .iter()
        .find(|e| e.dev_idx == DEV_ABS_MOUSE && e.ev_type == EV_ABS && e.code == ABS_X)
        .expect("ABS_X")
        .value;
    let expected_x = (vp.pan_x * ABS_MAX as f32) as i32;
    assert!((abs_x - expected_x).abs() <= 2);
}

#[test]
fn pointer_wait_all_up_blocks_secondary_down_new_gesture() {
    let mut h = Harness::new(TouchMode::Touchpad);

    // Enter WaitAllUp via one-shot right-click on primary down.
    h.engine.set_one_shot_right_click(true, &mut h.ui);
    h.frame(MOTION_ACTION_DOWN, 100, &[(400.0, 800.0)], 0);
    h.pkts.clear();
    h.ui.clear();

    // Putting a second finger down before lifting the first must NOT start a new 2-finger gesture.
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        120,
        &[(400.0, 800.0), (600.0, 800.0)],
        1,
    );
    h.frame(
        MOTION_ACTION_POINTER_UP,
        150,
        &[(400.0, 800.0), (600.0, 800.0)],
        1,
    );
    h.frame(MOTION_ACTION_UP, 170, &[(400.0, 800.0)], 0);
    assert!(h.pkts.evdev.is_empty());
    assert!(h.ui.ui.is_empty());

    // Enter WaitAllUp by lifting 1 finger during 2-finger scroll; re-adding a 2nd finger must also
    // stay suppressed until all fingers lift.
    h.frame(MOTION_ACTION_DOWN, 300, &[(400.0, 800.0)], 0);
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        310,
        &[(400.0, 800.0), (600.0, 800.0)],
        1,
    );
    h.frame(
        MOTION_ACTION_MOVE,
        340,
        &[(400.0, 740.0), (600.0, 740.0)],
        0,
    );
    h.frame(
        MOTION_ACTION_POINTER_UP,
        360,
        &[(400.0, 740.0), (600.0, 740.0)],
        1,
    );
    h.pkts.clear();
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        380,
        &[(400.0, 740.0), (600.0, 740.0)],
        1,
    );
    h.frame(
        MOTION_ACTION_MOVE,
        400,
        &[(400.0, 620.0), (600.0, 620.0)],
        0,
    );
    h.frame(
        MOTION_ACTION_POINTER_UP,
        420,
        &[(400.0, 620.0), (600.0, 620.0)],
        1,
    );
    h.frame(MOTION_ACTION_UP, 440, &[(400.0, 620.0)], 0);
    assert!(h.pkts.evdev.is_empty());
}

#[test]
fn pointer_three_to_two_finger_up_recomputes_zoom_span_without_jump() {
    let mut h = Harness::new(TouchMode::TouchPointer);

    // Enter TwoZooming with a 2-finger pinch spread.
    h.frame(MOTION_ACTION_DOWN, 100, &[(400.0, 1000.0)], 0);
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        110,
        &[(400.0, 1000.0), (600.0, 1000.0)],
        1,
    );
    h.frame(
        MOTION_ACTION_MOVE,
        130,
        &[(350.0, 1000.0), (650.0, 1000.0)],
        0,
    );
    h.frame(
        MOTION_ACTION_MOVE,
        150,
        &[(300.0, 1000.0), (700.0, 1000.0)],
        0,
    );
    let zoom_before = h.engine.viewport().zoom;
    assert!(zoom_before > 1.2, "expected active zoom, got {zoom_before}");

    // Transition 3 -> 2 pointers by lifting index 1; remaining pair has a wider span (600px vs 400px).
    h.frame(
        MOTION_ACTION_POINTER_UP,
        170,
        &[(300.0, 1000.0), (500.0, 1000.0), (900.0, 1000.0)],
        1,
    );
    // Stationary move with the remaining 2 pointers must keep zoom stable (no 1.5x jump).
    h.frame(
        MOTION_ACTION_MOVE,
        190,
        &[(300.0, 1000.0), (900.0, 1000.0)],
        0,
    );
    let zoom_after = h.engine.viewport().zoom;
    assert!(
        (zoom_after - zoom_before).abs() < 0.01,
        "zoom jumped from {zoom_before} to {zoom_after}"
    );
}

#[test]
fn three_finger_pointer_up_centroid_jump_does_not_trigger_swipe_or_cancel_tap() {
    let mut h = Harness::new(TouchMode::Multitouch);

    // Three wide-spaced fingers: centroid x = (100 + 200 + 900) / 3 = 400.
    h.frame(MOTION_ACTION_DOWN, 100, &[(100.0, 500.0)], 0);
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        105,
        &[(100.0, 500.0), (200.0, 500.0)],
        1,
    );
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        110,
        &[(100.0, 500.0), (200.0, 500.0), (900.0, 500.0)],
        2,
    );
    h.pkts.clear();
    h.ui.clear();

    // Lifting the rightmost finger shifts the 2-finger centroid from x=400 to x=150 (-250px!).
    // A subsequent 2-finger MOVE during lift-off must neither trigger PrevWindow nor cancel tap.
    h.frame(
        MOTION_ACTION_POINTER_UP,
        140,
        &[(100.0, 500.0), (200.0, 500.0), (900.0, 500.0)],
        2,
    );
    h.frame(
        MOTION_ACTION_MOVE,
        150,
        &[(100.0, 500.0), (200.0, 500.0)],
        0,
    );
    assert!(
        h.pkts.evdev.is_empty(),
        "unexpected keyboard swipe emitted on 3->2 lift: {:?}",
        h.pkts.evdev
    );

    h.frame(
        MOTION_ACTION_POINTER_UP,
        160,
        &[(100.0, 500.0), (200.0, 500.0)],
        1,
    );
    h.frame(MOTION_ACTION_UP, 170, &[(100.0, 500.0)], 0);
    assert!(h.ui.ui.contains(&DisplayInputEvent::ThreeFingerTap));
}
