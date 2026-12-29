use super::{Harness, RecordingSink};
use crate::evdev::{
    ABS_DISTANCE, ABS_MT_POSITION_X, ABS_MT_POSITION_Y, ABS_MT_SLOT, ABS_MT_TOOL_TYPE,
    ABS_MT_TRACKING_ID, ABS_PRESSURE, ABS_TILT_X, ABS_TILT_Y, ABS_X, ABS_Y, BTN_LEFT, BTN_STYLUS,
    BTN_TOOL_DOUBLETAP, BTN_TOOL_FINGER, BTN_TOOL_PEN, BTN_TOOL_QUADTAP, BTN_TOOL_QUINTTAP,
    BTN_TOOL_RUBBER, BTN_TOOL_TRIPLETAP, BTN_TOUCH, DEV_ABS_MOUSE, DEV_GRAPHICS_TABLET,
    DEV_KEYBOARD, DEV_REL_MOUSE, DEV_STYLUS, DEV_TOUCH, DEV_TOUCHPAD, EV_ABS, EV_KEY, EV_REL,
    EvdevBatch, MAX_EVENTS_PER_PACKET, MAX_PENDING_PACKETS, MT_TOOL_FINGER, MT_TOOL_PALM,
    OutboundPacketQueue, QueueEffect, REL_WHEEL_HI_RES, REL_X, SendOutcome,
    android_keycode_to_evdev, ascii_to_evdev, encode_geometry_packet, encode_ime_commit_packet,
    is_droppable_motion_packet, key_event_to_evdev,
};
use crate::ime::{ImeEngine, decode_modified_utf8};
use crate::types::{
    BUTTON_PRIMARY, KEY_ACTION_DOWN, MOTION_ACTION_CANCEL, MOTION_ACTION_DOWN, MOTION_ACTION_MOVE,
    PointerMotionEvent, TouchMode,
};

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
fn stylus_and_tablet_droppable_packet_classification_never_drops_ev_key() {
    fn encode(dev_idx: u8, events: &[(u16, u16, i32)]) -> Vec<u8> {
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

    for dev in [DEV_STYLUS, DEV_GRAPHICS_TABLET] {
        let pure_motion = encode(
            dev,
            &[
                (EV_ABS, ABS_X, 12_000),
                (EV_ABS, ABS_Y, 24_000),
                (EV_ABS, ABS_PRESSURE, 2048),
                (EV_ABS, ABS_TILT_X, 15),
                (EV_ABS, ABS_TILT_Y, -10),
                (EV_ABS, ABS_DISTANCE, 0),
            ],
        );
        assert!(is_droppable_motion_packet(&pure_motion));

        for key_code in [BTN_TOOL_PEN, BTN_TOOL_RUBBER, BTN_TOUCH, BTN_STYLUS] {
            let with_key = encode(
                dev,
                &[
                    (EV_KEY, key_code, 1),
                    (EV_ABS, ABS_X, 12_000),
                    (EV_ABS, ABS_Y, 24_000),
                ],
            );
            assert!(
                !is_droppable_motion_packet(&with_key),
                "device {dev} packet with EV_KEY {key_code:#x} must never be droppable"
            );
        }
    }

    let geom = encode_geometry_packet(DEV_GRAPHICS_TABLET, 72, 128);
    assert!(!is_droppable_motion_packet(&geom));
}

#[test]
fn touchpad_droppable_packet_classification_only_drops_pure_motion() {
    fn encode(events: &[(u16, u16, i32)]) -> Vec<u8> {
        let mut batch = EvdevBatch::new(DEV_TOUCHPAD, events.len() + 1);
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

    let pure_motion = encode(&[
        (EV_ABS, ABS_MT_SLOT, 0),
        (EV_ABS, ABS_MT_POSITION_X, 20_000),
        (EV_ABS, ABS_MT_POSITION_Y, 20_500),
        (EV_ABS, ABS_X, 20_000),
        (EV_ABS, ABS_Y, 20_500),
    ]);
    assert!(is_droppable_motion_packet(&pure_motion));

    for non_droppable in [
        encode(&[(EV_ABS, ABS_MT_SLOT, 0), (EV_ABS, ABS_MT_TRACKING_ID, 1)]),
        encode(&[(EV_ABS, ABS_MT_SLOT, 0), (EV_ABS, ABS_MT_TRACKING_ID, -1)]),
        encode(&[
            (EV_ABS, ABS_MT_SLOT, 0),
            (EV_ABS, ABS_MT_TOOL_TYPE, MT_TOOL_FINGER),
        ]),
        encode(&[
            (EV_ABS, ABS_MT_SLOT, 0),
            (EV_ABS, ABS_MT_TOOL_TYPE, MT_TOOL_PALM),
        ]),
        encode(&[(EV_KEY, BTN_TOUCH, 1), (EV_ABS, ABS_X, 20_000)]),
        encode(&[(EV_KEY, BTN_TOOL_FINGER, 1)]),
        encode(&[(EV_KEY, BTN_TOOL_DOUBLETAP, 1)]),
        encode(&[(EV_KEY, BTN_TOOL_TRIPLETAP, 1)]),
        encode(&[(EV_KEY, BTN_TOOL_QUADTAP, 1)]),
        encode(&[(EV_KEY, BTN_TOOL_QUINTTAP, 1)]),
    ] {
        assert!(!is_droppable_motion_packet(&non_droppable));
    }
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
