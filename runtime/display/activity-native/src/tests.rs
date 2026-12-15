use crate::engine::InputEngine;
use crate::evdev::{
    ABS_MAX, ABS_MT_POSITION_X, ABS_MT_POSITION_Y, ABS_MT_TRACKING_ID, ABS_X, ABS_Y, BTN_LEFT,
    BTN_RIGHT, BTN_TOUCH, DEV_ABS_MOUSE, DEV_IME_COMMIT, DEV_KEYBOARD, DEV_REL_MOUSE, DEV_TOUCH,
    EV_ABS, EV_KEY, EV_REL, EV_SYN, EVENT_SIZE_BYTES, KEY_BACKSPACE, KEY_LEFTALT, KEY_LEFTCTRL,
    KEY_LEFTMETA, KEY_LEFTSHIFT, KEY_TAB, PACKET_HEADER_BYTES, REL_WHEEL, REL_WHEEL_HI_RES, REL_X,
    android_keycode_to_evdev, ascii_to_evdev, key_event_to_evdev,
};
use crate::ime::{IME_SENTINEL, ImeEngine, TextInputSnapshot, decode_modified_utf8};
use crate::types::{
    ActivityUiEvent, BUTTON_PRIMARY, GestureFeedback, MOTION_ACTION_CANCEL, MOTION_ACTION_DOWN,
    MOTION_ACTION_MOVE, MOTION_ACTION_POINTER_DOWN, MOTION_ACTION_POINTER_UP, MOTION_ACTION_UP,
    MotionSample, PacketSink, PointerMotionEvent, TouchMode, TouchPoint, UiEventSink,
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct DecodedEvdev {
    dev_idx: u8,
    ev_type: u16,
    code: u16,
    value: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DecodedIme {
    preedit: String,
    commit: String,
    clear_preedit: bool,
    delete_before: i32,
    delete_after: i32,
}

#[derive(Default)]
struct RecordingSink {
    evdev: Vec<DecodedEvdev>,
    ime: Vec<DecodedIme>,
    ui: Vec<ActivityUiEvent>,
}

impl RecordingSink {
    fn clear(&mut self) {
        self.evdev.clear();
        self.ime.clear();
        self.ui.clear();
    }
}

impl PacketSink for RecordingSink {
    fn send_packet(&mut self, bytes: &[u8]) {
        assert!(bytes.len() >= PACKET_HEADER_BYTES);
        let dev_idx = bytes[0];
        if dev_idx == DEV_IME_COMMIT {
            assert!(bytes.len() >= 20);
            let clear_preedit = bytes[1] != 0;
            let delete_before = i32::from_le_bytes(bytes[4..8].try_into().unwrap());
            let delete_after = i32::from_le_bytes(bytes[8..12].try_into().unwrap());
            let preedit_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
            let commit_len = u32::from_le_bytes(bytes[16..20].try_into().unwrap()) as usize;
            assert_eq!(bytes.len(), 20 + preedit_len + commit_len);
            let preedit = std::str::from_utf8(&bytes[20..20 + preedit_len])
                .unwrap()
                .to_owned();
            let commit = std::str::from_utf8(&bytes[20 + preedit_len..])
                .unwrap()
                .to_owned();
            self.ime.push(DecodedIme {
                preedit,
                commit,
                clear_preedit,
                delete_before,
                delete_after,
            });
            return;
        }
        let count = usize::from(bytes[1]);
        assert_eq!(bytes.len(), PACKET_HEADER_BYTES + count * EVENT_SIZE_BYTES);
        for i in 0..count {
            let off = PACKET_HEADER_BYTES + i * EVENT_SIZE_BYTES;
            let ev_type = u16::from_le_bytes(bytes[off + 16..off + 18].try_into().unwrap());
            let code = u16::from_le_bytes(bytes[off + 18..off + 20].try_into().unwrap());
            let value = i32::from_le_bytes(bytes[off + 20..off + 24].try_into().unwrap());
            if ev_type != EV_SYN {
                self.evdev.push(DecodedEvdev {
                    dev_idx,
                    ev_type,
                    code,
                    value,
                });
            }
        }
    }
}

impl UiEventSink for RecordingSink {
    fn emit_ui(&mut self, event: ActivityUiEvent) {
        self.ui.push(event);
    }
}

struct Harness {
    engine: InputEngine,
    pkts: RecordingSink,
    ui: RecordingSink,
}

impl Harness {
    fn new(mode: TouchMode) -> Self {
        let mut engine = InputEngine::new();
        let mut pkts = RecordingSink::default();
        let mut ui = RecordingSink::default();
        engine.set_view_metrics(1000, 2000, 2.0);
        engine.set_touch_mode(mode, 0, &mut pkts, &mut ui);
        pkts.clear();
        ui.clear();
        Self { engine, pkts, ui }
    }

    fn frame(&mut self, action: i32, time_ms: i64, pts: &[(f32, f32)], index: usize) {
        let points: Vec<TouchPoint> = pts
            .iter()
            .enumerate()
            .map(|(i, &(x, y))| TouchPoint { id: i as i32, x, y })
            .collect();
        let sample = MotionSample {
            action,
            action_index: index,
            time_ms,
            points: &points,
        };
        self.engine
            .process_touch(sample, &mut self.pkts, &mut self.ui);
    }
}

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
            .contains(&ActivityUiEvent::OneShotRightClickChanged { armed: false })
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
    assert!(h.ui.ui.contains(&ActivityUiEvent::ThreeFingerTap));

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
    assert!(h.ui.ui.contains(&ActivityUiEvent::GestureFeedback {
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
fn scroll_hi_res_and_sticky_ascii_and_release_all() {
    let mut h = Harness::new(TouchMode::Multitouch);
    h.engine.send_scroll(-120, 0, 2000, &mut h.pkts);
    assert_eq!(
        h.pkts.evdev,
        vec![
            DecodedEvdev {
                dev_idx: DEV_REL_MOUSE,
                ev_type: EV_REL,
                code: REL_WHEEL_HI_RES,
                value: -120,
            },
            DecodedEvdev {
                dev_idx: DEV_REL_MOUSE,
                ev_type: EV_REL,
                code: REL_WHEEL,
                value: -1,
            },
        ]
    );

    h.pkts.clear();
    assert!(
        h.engine
            .toggle_sticky_modifier(KEY_LEFTCTRL, 2000, &mut h.pkts, &mut h.ui)
    );
    assert!(h.engine.has_sticky_modifiers());
    h.engine.send_ascii_text("c", 2000, &mut h.pkts, &mut h.ui);
    assert!(!h.engine.has_sticky_modifiers());
    let codes: Vec<(u16, i32)> = h.pkts.evdev.iter().map(|e| (e.code, e.value)).collect();
    assert_eq!(
        codes,
        vec![(KEY_LEFTCTRL, 1), (46, 1), (46, 0), (KEY_LEFTCTRL, 0)]
    );

    // Release all clears active touch & virtual mouse button.
    h.frame(MOTION_ACTION_DOWN, 2100, &[(500.0, 500.0)], 0);
    h.engine
        .set_virtual_mouse_button(BTN_LEFT, true, 2100, &mut h.pkts, &mut h.ui);
    h.pkts.clear();
    h.engine.release_all(2200, &mut h.pkts, &mut h.ui);
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_TOUCH && e.code == ABS_MT_TRACKING_ID && e.value == -1)
    );
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_REL_MOUSE && e.code == BTN_LEFT && e.value == 0)
    );
}

#[test]
fn ime_engine_handles_cjk_preedit_commit_backspace_emoji_and_ascii_fallback() {
    let mut h = Harness::new(TouchMode::Multitouch);

    // 1. Guest IME active: CJK pinyin composing -> commit -> backspace -> sentinel reset.
    h.engine.set_guest_ime_state(true, 0);
    h.engine.mark_ime_reset_to_sentinel();

    // Sentinel echo ignored.
    let reset = h.engine.process_ime_snapshot(
        &TextInputSnapshot {
            text: IME_SENTINEL.to_owned(),
            sel_start_u16: 1,
            sel_end_u16: 1,
            comp_start_u16: -1,
            comp_end_u16: -1,
        },
        100,
        &mut h.pkts,
        &mut h.ui,
    );
    assert!(!reset);
    assert!(h.pkts.ime.is_empty());

    // Preedit "ni" after sentinel (UTF-16 span 1..3).
    h.engine.process_ime_snapshot(
        &TextInputSnapshot {
            text: format!("{IME_SENTINEL}ni"),
            sel_start_u16: 3,
            sel_end_u16: 3,
            comp_start_u16: 1,
            comp_end_u16: 3,
        },
        110,
        &mut h.pkts,
        &mut h.ui,
    );
    assert_eq!(
        h.pkts.ime,
        vec![DecodedIme {
            preedit: "ni".to_owned(),
            commit: String::new(),
            clear_preedit: false,
            delete_before: 0,
            delete_after: 0,
        }]
    );

    // Commit "你" (composing cleared).
    h.pkts.clear();
    h.engine.process_ime_snapshot(
        &TextInputSnapshot {
            text: format!("{IME_SENTINEL}你"),
            sel_start_u16: 2,
            sel_end_u16: 2,
            comp_start_u16: -1,
            comp_end_u16: -1,
        },
        120,
        &mut h.pkts,
        &mut h.ui,
    );
    assert_eq!(
        h.pkts.ime,
        vec![DecodedIme {
            preedit: String::new(),
            commit: "你".to_owned(),
            clear_preedit: true,
            delete_before: 0,
            delete_after: 0,
        }]
    );

    // Pure Backspace deletes "你" via KEY_BACKSPACE (works in both VTE terminals & GTK text fields).
    h.pkts.clear();
    let reset = h.engine.process_ime_snapshot(
        &TextInputSnapshot {
            text: IME_SENTINEL.to_owned(),
            sel_start_u16: 1,
            sel_end_u16: 1,
            comp_start_u16: -1,
            comp_end_u16: -1,
        },
        130,
        &mut h.pkts,
        &mut h.ui,
    );
    assert!(!reset);
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_KEYBOARD && e.code == KEY_BACKSPACE && e.value == 1)
    );

    // Backspace through sentinel -> emits KEY_BACKSPACE AND requests sentinel re-arm.
    h.pkts.clear();
    let reset = h.engine.process_ime_snapshot(
        &TextInputSnapshot {
            text: String::new(),
            sel_start_u16: 0,
            sel_end_u16: 0,
            comp_start_u16: -1,
            comp_end_u16: -1,
        },
        140,
        &mut h.pkts,
        &mut h.ui,
    );
    assert!(reset);
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_KEYBOARD && e.code == KEY_BACKSPACE && e.value == 1)
    );

    // In-place autocorrect replacement while guest IME is active uses delete_surrounding_text.
    h.pkts.clear();
    h.engine.process_ime_snapshot(
        &TextInputSnapshot {
            text: format!("{IME_SENTINEL}teh"),
            sel_start_u16: 4,
            sel_end_u16: 4,
            comp_start_u16: -1,
            comp_end_u16: -1,
        },
        145,
        &mut h.pkts,
        &mut h.ui,
    );
    h.pkts.clear();
    h.engine.process_ime_snapshot(
        &TextInputSnapshot {
            text: format!("{IME_SENTINEL}the"),
            sel_start_u16: 4,
            sel_end_u16: 4,
            comp_start_u16: -1,
            comp_end_u16: -1,
        },
        150,
        &mut h.pkts,
        &mut h.ui,
    );
    assert_eq!(h.pkts.ime.len(), 2);
    assert_eq!(h.pkts.ime[0].delete_before, 2);
    assert_eq!(h.pkts.ime[1].commit, "he");
    h.engine.mark_ime_reset_to_sentinel();

    // 2. Guest IME inactive (e.g. terminal): ASCII goes to evdev keys, backspace -> KEY_BACKSPACE.
    h.engine.set_guest_ime_state(false, 0);
    h.pkts.clear();
    h.engine.process_ime_snapshot(
        &TextInputSnapshot {
            text: format!("{IME_SENTINEL}ls"),
            sel_start_u16: 3,
            sel_end_u16: 3,
            comp_start_u16: -1,
            comp_end_u16: -1,
        },
        200,
        &mut h.pkts,
        &mut h.ui,
    );
    assert!(h.pkts.ime.is_empty());
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_KEYBOARD && e.code == 38 && e.value == 1)
    );
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_KEYBOARD && e.code == 31 && e.value == 1)
    );

    h.pkts.clear();
    h.engine.process_ime_snapshot(
        &TextInputSnapshot {
            text: format!("{IME_SENTINEL}l"),
            sel_start_u16: 2,
            sel_end_u16: 2,
            comp_start_u16: -1,
            comp_end_u16: -1,
        },
        210,
        &mut h.pkts,
        &mut h.ui,
    );
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_KEYBOARD && e.code == KEY_BACKSPACE && e.value == 1)
    );
}

#[test]
fn modified_utf8_decodes_cesu8_emoji_surrogate_pairs_and_key_mappings() {
    // 😀 (U+1F600) in JNI Modified UTF-8: surrogate pair 0xD83D 0xDE00 -> ED A0 BD ED B8 80
    let cesu8 = [0x68, 0x69, 0xED, 0xA0, 0xBD, 0xED, 0xB8, 0x80];
    assert_eq!(decode_modified_utf8(&cesu8), "hi😀");

    // Keycode & ASCII mapping sanity checks.
    assert_eq!(key_event_to_evdev(30, 0), 30);
    assert_eq!(android_keycode_to_evdev(66), 28); // ENTER
    assert_eq!(ascii_to_evdev('A'), Some((30, true)));
    assert_eq!(ascii_to_evdev('a'), Some((30, false)));
    assert_eq!(ascii_to_evdev('!'), Some((2, true)));
    assert_eq!(ImeEngine::editor_config(9).input_type & 0x80, 0x80); // password

    // Historical samples in multitouch update position monotonically.
    let mut h = Harness::new(TouchMode::Multitouch);
    h.frame(MOTION_ACTION_DOWN, 10, &[(100.0, 200.0)], 0);
    h.pkts.clear();
    h.frame(MOTION_ACTION_MOVE, 14, &[(150.0, 220.0)], 0);
    h.frame(MOTION_ACTION_MOVE, 18, &[(200.0, 240.0)], 0);
    let mt_xs: Vec<i32> = h
        .pkts
        .evdev
        .iter()
        .filter(|e| e.code == ABS_MT_POSITION_X)
        .map(|e| e.value)
        .collect();
    let mt_ys: Vec<i32> = h
        .pkts
        .evdev
        .iter()
        .filter(|e| e.code == ABS_MT_POSITION_Y)
        .map(|e| e.value)
        .collect();
    assert_eq!(mt_xs.len(), 2);
    assert!(mt_xs[1] > mt_xs[0]);
    assert!(mt_ys[1] > mt_ys[0]);
}

#[test]
fn mouse_cancel_releases_held_buttons() {
    let mut h = Harness::new(TouchMode::Touchpad);
    h.engine.process_mouse(
        PointerMotionEvent {
            action: MOTION_ACTION_DOWN,
            relative: false,
            x: 100.0,
            y: 200.0,
            button_state: BUTTON_PRIMARY,
            vscroll: 0.0,
            hscroll: 0.0,
            time_ms: 10,
        },
        &mut h.pkts,
    );
    h.pkts.clear();
    h.engine.process_mouse(
        PointerMotionEvent {
            action: MOTION_ACTION_CANCEL,
            relative: false,
            x: 100.0,
            y: 200.0,
            button_state: BUTTON_PRIMARY,
            vscroll: 0.0,
            hscroll: 0.0,
            time_ms: 20,
        },
        &mut h.pkts,
    );
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_ABS_MOUSE && e.code == BTN_LEFT && e.value == 0)
    );
}
