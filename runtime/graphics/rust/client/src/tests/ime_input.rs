use super::{DecodedEvdev, DecodedIme, Harness};
use crate::evdev::{
    ABS_MT_TRACKING_ID, BTN_LEFT, DEV_KEYBOARD, DEV_REL_MOUSE, DEV_TOUCH, EV_REL, KEY_BACKSPACE,
    KEY_LEFTCTRL, REL_WHEEL, REL_WHEEL_HI_RES,
};
use crate::ime::{IME_SENTINEL, TextInputSnapshot};
use crate::types::{MOTION_ACTION_DOWN, TouchMode};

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
    assert_eq!(h.pkts.ime.len(), 1);
    assert_eq!(h.pkts.ime[0].delete_before, 2);
    assert_eq!(h.pkts.ime[0].commit, "he");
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
fn ime_full_replacement_strips_sentinel_without_over_deleting() {
    let mut h = Harness::new(TouchMode::Multitouch);
    h.engine.set_guest_ime_state(true, 0);
    h.engine.mark_ime_reset_to_sentinel();

    // Commit "abc" after sentinel.
    h.engine.process_ime_snapshot(
        &TextInputSnapshot {
            text: format!("{IME_SENTINEL}abc"),
            sel_start_u16: 4,
            sel_end_u16: 4,
            comp_start_u16: -1,
            comp_end_u16: -1,
        },
        100,
        &mut h.pkts,
        &mut h.ui,
    );
    h.pkts.clear();

    // Full-buffer replacement drops the leading sentinel and replaces "abc" -> "xyz".
    // Must delete exactly 3 UTF-16 code units ("abc"), NOT 4 ("\u{200B}abc").
    h.engine.process_ime_snapshot(
        &TextInputSnapshot {
            text: "xyz".to_owned(),
            sel_start_u16: 3,
            sel_end_u16: 3,
            comp_start_u16: -1,
            comp_end_u16: -1,
        },
        120,
        &mut h.pkts,
        &mut h.ui,
    );
    assert_eq!(h.pkts.ime.len(), 1);
    assert_eq!(h.pkts.ime[0].delete_before, 3);
    assert_eq!(h.pkts.ime[0].commit, "xyz");

    // Replacing a sentinel-only buffer directly with new text must not delete 1 extra char.
    h.engine.mark_ime_reset_to_sentinel();
    h.pkts.clear();
    h.engine.process_ime_snapshot(
        &TextInputSnapshot {
            text: "hello".to_owned(),
            sel_start_u16: 5,
            sel_end_u16: 5,
            comp_start_u16: -1,
            comp_end_u16: -1,
        },
        140,
        &mut h.pkts,
        &mut h.ui,
    );
    assert_eq!(h.pkts.ime.len(), 1);
    assert_eq!(h.pkts.ime[0].delete_before, 0);
    assert_eq!(h.pkts.ime[0].commit, "hello");
    assert!(h.pkts.evdev.is_empty());

    // Starting composition directly without the sentinel must not emit a spurious Backspace.
    h.engine.mark_ime_reset_to_sentinel();
    h.pkts.clear();
    h.engine.process_ime_snapshot(
        &TextInputSnapshot {
            text: "ni".to_owned(),
            sel_start_u16: 2,
            sel_end_u16: 2,
            comp_start_u16: 0,
            comp_end_u16: 2,
        },
        160,
        &mut h.pkts,
        &mut h.ui,
    );
    assert!(h.pkts.evdev.is_empty());
    assert_eq!(h.pkts.ime.len(), 1);
    assert_eq!(h.pkts.ime[0].preedit, "ni");
    assert_eq!(h.pkts.ime[0].delete_before, 0);
}

#[test]
fn ime_soft_sentinel_reset_does_not_duplicate_inflight_keystrokes() {
    let mut h = Harness::new(TouchMode::Multitouch);
    h.engine.set_guest_ime_state(true, 0);
    h.engine.mark_ime_reset_to_sentinel();

    // Grow buffer past MAX_IDLE_BUFFER_BYTES (256) to trigger a soft sentinel reset.
    let long_base = "a".repeat(260);
    let len_u16 = (1 + long_base.len()) as i32;
    let reset = h.engine.process_ime_snapshot(
        &TextInputSnapshot {
            text: format!("{IME_SENTINEL}{long_base}"),
            sel_start_u16: len_u16,
            sel_end_u16: len_u16,
            comp_start_u16: -1,
            comp_end_u16: -1,
        },
        100,
        &mut h.pkts,
        &mut h.ui,
    );
    assert!(reset);
    assert_eq!(h.pkts.ime.len(), 1);
    assert_eq!(h.pkts.ime[0].commit, long_base);

    // Another keystroke arrives from the Android UI thread BEFORE `push_sentinel_state` executes:
    // must emit ONLY "b" (not all 260 old bytes) and not re-request a duplicate reset.
    h.pkts.clear();
    let reset2 = h.engine.process_ime_snapshot(
        &TextInputSnapshot {
            text: format!("{IME_SENTINEL}{long_base}b"),
            sel_start_u16: len_u16 + 1,
            sel_end_u16: len_u16 + 1,
            comp_start_u16: -1,
            comp_end_u16: -1,
        },
        110,
        &mut h.pkts,
        &mut h.ui,
    );
    assert!(!reset2);
    assert_eq!(h.pkts.ime.len(), 1);
    assert_eq!(h.pkts.ime[0].commit, "b");
    assert_eq!(h.pkts.ime[0].delete_before, 0);

    // Now the delayed sentinel echo arrives: must reset internal baseline with zero deletions.
    h.pkts.clear();
    let reset3 = h.engine.process_ime_snapshot(
        &TextInputSnapshot {
            text: IME_SENTINEL.to_owned(),
            sel_start_u16: 1,
            sel_end_u16: 1,
            comp_start_u16: -1,
            comp_end_u16: -1,
        },
        120,
        &mut h.pkts,
        &mut h.ui,
    );
    assert!(!reset3);
    assert!(h.pkts.ime.is_empty());
    assert!(h.pkts.evdev.is_empty());

    // Subsequent keystroke after echo emits cleanly.
    h.pkts.clear();
    h.engine.process_ime_snapshot(
        &TextInputSnapshot {
            text: format!("{IME_SENTINEL}c"),
            sel_start_u16: 2,
            sel_end_u16: 2,
            comp_start_u16: -1,
            comp_end_u16: -1,
        },
        130,
        &mut h.pkts,
        &mut h.ui,
    );
    assert_eq!(h.pkts.ime.len(), 1);
    assert_eq!(h.pkts.ime[0].commit, "c");

    // Coalesced reset case 1: UI thread coalesces >256B sentinel reset + "c" (same first char as
    // the old buffer!) into one callback — must emit "c" with zero spurious deletions.
    h.pkts.clear();
    let reset4 = h.engine.process_ime_snapshot(
        &TextInputSnapshot {
            text: format!("{IME_SENTINEL}c{long_base}"),
            sel_start_u16: len_u16 + 1,
            sel_end_u16: len_u16 + 1,
            comp_start_u16: -1,
            comp_end_u16: -1,
        },
        140,
        &mut h.pkts,
        &mut h.ui,
    );
    assert!(reset4);
    h.pkts.clear();
    h.engine.process_ime_snapshot(
        &TextInputSnapshot {
            text: format!("{IME_SENTINEL}c"),
            sel_start_u16: 2,
            sel_end_u16: 2,
            comp_start_u16: -1,
            comp_end_u16: -1,
        },
        150,
        &mut h.pkts,
        &mut h.ui,
    );
    assert_eq!(h.pkts.ime.len(), 1);
    assert_eq!(h.pkts.ime[0].delete_before, 0);
    assert_eq!(h.pkts.ime[0].commit, "c");
    assert!(h.pkts.evdev.is_empty());

    // Coalesced reset case 2: backspace through sentinel -> UI coalesces reset + "k" -> later
    // backspace back to sentinel must emit KEY_BACKSPACE rather than being swallowed as echo.
    h.engine.mark_ime_reset_to_sentinel();
    h.pkts.clear();
    let empty_reset = h.engine.process_ime_snapshot(
        &TextInputSnapshot {
            text: String::new(),
            sel_start_u16: 0,
            sel_end_u16: 0,
            comp_start_u16: -1,
            comp_end_u16: -1,
        },
        160,
        &mut h.pkts,
        &mut h.ui,
    );
    assert!(empty_reset);
    h.pkts.clear();
    h.engine.process_ime_snapshot(
        &TextInputSnapshot {
            text: format!("{IME_SENTINEL}k"),
            sel_start_u16: 2,
            sel_end_u16: 2,
            comp_start_u16: -1,
            comp_end_u16: -1,
        },
        170,
        &mut h.pkts,
        &mut h.ui,
    );
    assert_eq!(h.pkts.ime.len(), 1);
    assert_eq!(h.pkts.ime[0].commit, "k");
    h.pkts.clear();
    h.engine.process_ime_snapshot(
        &TextInputSnapshot {
            text: IME_SENTINEL.to_owned(),
            sel_start_u16: 1,
            sel_end_u16: 1,
            comp_start_u16: -1,
            comp_end_u16: -1,
        },
        180,
        &mut h.pkts,
        &mut h.ui,
    );
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_KEYBOARD && e.code == KEY_BACKSPACE && e.value == 1),
        "backspace after coalesced empty-buffer reset must not be swallowed as sentinel echo"
    );
}

#[test]
fn ime_batch_cancels_stale_sentinel_reset_when_fresh_text_arrives() {
    let mut h = Harness::new(TouchMode::Multitouch);
    h.engine.set_guest_ime_state(true, 0);
    h.engine.mark_ime_reset_to_sentinel();

    let snapshots = [
        TextInputSnapshot {
            text: String::new(),
            sel_start_u16: 0,
            sel_end_u16: 0,
            comp_start_u16: -1,
            comp_end_u16: -1,
        },
        TextInputSnapshot {
            text: "a".to_owned(),
            sel_start_u16: 1,
            sel_end_u16: 1,
            comp_start_u16: -1,
            comp_end_u16: -1,
        },
    ];
    let needs_reset = h
        .engine
        .process_ime_snapshots(&snapshots, 100, &mut h.pkts, &mut h.ui);
    assert!(
        !needs_reset,
        "stale sentinel reset would wipe freshly typed text in the same batch"
    );
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_KEYBOARD && e.code == KEY_BACKSPACE && e.value == 1)
    );
    assert_eq!(h.pkts.ime.len(), 1);
    assert_eq!(h.pkts.ime[0].commit, "a");

    h.pkts.clear();
    let needs_reset_empty = h.engine.process_ime_snapshots(
        &[TextInputSnapshot {
            text: String::new(),
            sel_start_u16: 0,
            sel_end_u16: 0,
            comp_start_u16: -1,
            comp_end_u16: -1,
        }],
        120,
        &mut h.pkts,
        &mut h.ui,
    );
    assert!(needs_reset_empty);
}
