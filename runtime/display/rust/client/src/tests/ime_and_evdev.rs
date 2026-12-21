use super::{DecodedEvdev, DecodedIme, Harness, RecordingSink};
use crate::evdev::{
    ABS_MT_POSITION_X, ABS_MT_POSITION_Y, ABS_MT_SLOT, ABS_MT_TRACKING_ID, ABS_X, ABS_Y, BTN_LEFT,
    BTN_TOUCH, DEV_ABS_MOUSE, DEV_KEYBOARD, DEV_REL_MOUSE, DEV_TOUCH, EV_ABS, EV_KEY, EV_REL,
    EvdevBatch, KEY_BACKSPACE, KEY_LEFTCTRL, MAX_EVENTS_PER_PACKET, MAX_PENDING_PACKETS,
    OutboundPacketQueue, QueueEffect, REL_WHEEL, REL_WHEEL_HI_RES, REL_X, SendOutcome,
    android_keycode_to_evdev, ascii_to_evdev, encode_ime_commit_packet, is_droppable_motion_packet,
    key_event_to_evdev,
};
use crate::ime::{IME_SENTINEL, ImeEngine, TextInputSnapshot, decode_modified_utf8};
use crate::types::{
    BUTTON_PRIMARY, KEY_ACTION_DOWN, MOTION_ACTION_CANCEL, MOTION_ACTION_DOWN, MOTION_ACTION_MOVE,
    PointerMotionEvent, TouchMode,
};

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
fn evdev_batch_chunks_large_combos_and_batches_without_u8_truncation() {
    let mut h = Harness::new(TouchMode::Multitouch);

    // 80-key combo produces 320 events (160 EV_KEY + 160 EV_SYN) > 255.
    let combo: Vec<u16> = (1..=80).collect();
    h.engine.send_key_combo(&combo, 1000, &mut h.pkts);
    assert!(
        h.pkts.packet_count >= 2,
        "expected chunked packets, got {}",
        h.pkts.packet_count
    );
    assert_eq!(h.pkts.evdev.len(), 160);
    for (i, &code) in combo.iter().enumerate() {
        assert_eq!(h.pkts.evdev[i].code, code);
        assert_eq!(h.pkts.evdev[i].value, 1);
    }
    for (i, &code) in combo.iter().rev().enumerate() {
        assert_eq!(h.pkts.evdev[80 + i].code, code);
        assert_eq!(h.pkts.evdev[80 + i].value, 0);
    }

    // Direct EvdevBatch with >255 events also chunks cleanly in flush().
    let mut sink = RecordingSink::default();
    let total_events = MAX_EVENTS_PER_PACKET + 45;
    let mut batch = EvdevBatch::new(DEV_KEYBOARD, total_events);
    for code in 1..=(total_events as u16) {
        batch.add(EV_KEY, code, 1, 2000);
    }
    batch.flush(&mut sink);
    assert_eq!(sink.packet_count, 2);
    assert_eq!(sink.evdev.len(), total_events);

    // release_all with >255 pressed keys chunks cleanly without truncating count.
    h.pkts.clear();
    for scan in 1..=255 {
        h.engine
            .process_key(KEY_ACTION_DOWN, scan, 0, 0, 3000, &mut h.pkts, &mut h.ui);
    }
    h.pkts.clear();
    h.engine.release_all(3100, &mut h.pkts, &mut h.ui);
    assert!(h.pkts.packet_count >= 2);
    assert_eq!(h.pkts.evdev.len(), 255);
    assert!(h.pkts.evdev.iter().all(|e| e.value == 0));
}

#[test]
fn outbound_packet_queue_drops_motion_and_queues_state_changes_fifo() {
    fn encode_batch(dev_idx: u8, events: &[(u16, u16, i32)]) -> Vec<u8> {
        let mut batch = EvdevBatch::new(dev_idx, events.len() + 1);
        for &(ev_type, code, value) in events {
            batch.add(ev_type, code, value, 100);
        }
        batch.syn(100);
        struct Capture(Vec<u8>);
        impl crate::types::PacketSink for Capture {
            fn send_packet(&mut self, bytes: &[u8]) {
                self.0 = bytes.to_vec();
            }
        }
        let mut cap = Capture(Vec::new());
        batch.flush(&mut cap);
        cap.0
    }

    let touch_move = encode_batch(
        DEV_TOUCH,
        &[
            (EV_ABS, ABS_MT_SLOT, 0),
            (EV_ABS, ABS_MT_POSITION_X, 1000),
            (EV_ABS, ABS_MT_POSITION_Y, 2000),
            (EV_ABS, ABS_X, 1000),
            (EV_ABS, ABS_Y, 2000),
        ],
    );
    let touch_down = encode_batch(
        DEV_TOUCH,
        &[
            (EV_ABS, ABS_MT_SLOT, 0),
            (EV_ABS, ABS_MT_TRACKING_ID, 1),
            (EV_KEY, BTN_TOUCH, 1),
        ],
    );
    let rel_move = encode_batch(DEV_REL_MOUSE, &[(EV_REL, REL_X, 5)]);
    let rel_scroll = encode_batch(DEV_REL_MOUSE, &[(EV_REL, REL_WHEEL_HI_RES, 120)]);
    let rel_click = encode_batch(DEV_REL_MOUSE, &[(EV_KEY, BTN_LEFT, 1)]);
    let abs_move = encode_batch(DEV_ABS_MOUSE, &[(EV_ABS, ABS_X, 100), (EV_ABS, ABS_Y, 200)]);
    let key_down = encode_batch(DEV_KEYBOARD, &[(EV_KEY, 30, 1)]);
    let key_up = encode_batch(DEV_KEYBOARD, &[(EV_KEY, 30, 0)]);
    let ime_pkt = encode_ime_commit_packet("", "hi", true, 0, 0);

    assert!(is_droppable_motion_packet(&touch_move));
    assert!(is_droppable_motion_packet(&rel_move));
    assert!(is_droppable_motion_packet(&rel_scroll));
    assert!(is_droppable_motion_packet(&abs_move));
    assert!(!is_droppable_motion_packet(&touch_down));
    assert!(!is_droppable_motion_packet(&rel_click));
    assert!(!is_droppable_motion_packet(&key_down));
    assert!(!is_droppable_motion_packet(&key_up));
    assert!(!is_droppable_motion_packet(&ime_pkt));

    let mut q = OutboundPacketQueue::new();

    // Motion packet hitting WouldBlock is dropped without arming write watch.
    assert_eq!(
        q.send_with(&rel_move, true, |_| SendOutcome::WouldBlock),
        QueueEffect::Idle
    );
    assert!(q.is_empty());

    // Non-droppable key down hitting WouldBlock is queued and requests write watch.
    assert_eq!(
        q.send_with(&key_down, true, |_| SendOutcome::WouldBlock),
        QueueEffect::NeedsWriteWatch
    );
    assert_eq!(q.len(), 1);

    // While queue is non-empty, motion packet is dropped (never sent ahead of key_down),
    // while key_up is queued behind key_down in FIFO order.
    assert_eq!(
        q.send_with(&touch_move, true, |_| SendOutcome::WouldBlock),
        QueueEffect::NeedsWriteWatch
    );
    assert_eq!(q.len(), 1);
    assert_eq!(
        q.send_with(&key_up, true, |_| SendOutcome::WouldBlock),
        QueueEffect::NeedsWriteWatch
    );
    assert_eq!(q.len(), 2);

    // Flushing drains in strict FIFO order and returns Idle to clear ALOOPER_EVENT_OUTPUT.
    let mut delivered = Vec::new();
    assert_eq!(
        q.flush_with(|pkt| {
            delivered.push(pkt.to_vec());
            SendOutcome::Sent
        }),
        QueueEffect::Idle
    );
    assert!(q.is_empty());
    assert_eq!(delivered, vec![key_down.clone(), key_up.clone()]);

    // Bounded capacity cap prevents unbounded memory growth.
    for i in 0..(MAX_PENDING_PACKETS + 10) {
        let pkt = encode_batch(DEV_KEYBOARD, &[(EV_KEY, (i as u16) + 1, 1)]);
        assert_eq!(
            q.send_with(&pkt, true, |_| SendOutcome::WouldBlock),
            QueueEffect::NeedsWriteWatch
        );
    }
    assert_eq!(q.len(), MAX_PENDING_PACKETS);

    // Fatal send error clears queue and requests dead-FD detach.
    assert_eq!(
        q.flush_with(|_| SendOutcome::Fatal),
        QueueEffect::DetachDeadFd
    );
    assert!(q.is_empty());

    // Oversized packet drops only that packet without detaching FD.
    assert_eq!(
        q.send_with(&key_down, true, |_| SendOutcome::TooLarge),
        QueueEffect::Idle
    );
    assert!(q.is_empty());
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

#[test]
fn ime_batch_cancels_stale_sentinel_reset_when_fresh_text_arrives() {
    let mut h = Harness::new(TouchMode::Multitouch);
    h.engine.set_guest_ime_state(true, 0);
    h.engine.mark_ime_reset_to_sentinel();

    // Batch contains:
    // 1. Backspace through sentinel -> buffer becomes empty (requests soft sentinel reset).
    // 2. Fresh keystroke "a" typed before the looper drained -> buffer now holds "a".
    // The batch must NOT push a sentinel reset that would overwrite "a" in Android's EditText.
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

    // Subsequent backspace back to empty must now cleanly trigger sentinel reset again.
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

#[test]
fn session_token_guard_ignores_stale_instance_release_after_recreation() {
    let guard = crate::types::SessionTokenGuard::new();
    let old_token = guard.claim();
    assert!(guard.is_active(old_token));

    // Activity recreated: new instance claims a newer generation token before old onDestroy runs.
    let new_token = guard.claim();
    assert!(!guard.is_active(old_token));
    assert!(guard.is_active(new_token));

    // Old instance teardown must be a no-op and keep new instance active.
    assert!(!guard.release_if_active(old_token));
    assert!(guard.is_active(new_token));

    // New instance teardown releases cleanly.
    assert!(guard.release_if_active(new_token));
    assert!(!guard.is_active(new_token));
}
