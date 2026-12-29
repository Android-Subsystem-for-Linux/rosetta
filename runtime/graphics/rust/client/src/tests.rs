mod captured_touchpad;
mod edge_guard;
mod evdev_queue;
mod gestures;
mod ime_input;
mod ime_viewport;
mod pointer_companion;
mod stylus_tablet;

use crate::engine::InputEngine;
use crate::evdev::{
    DEV_GEOMETRY, DEV_IME_COMMIT, EV_SYN, EVENT_SIZE_BYTES, GEOMETRY_PACKET_BYTES,
    PACKET_HEADER_BYTES,
};
use crate::types::{
    DisplayInputEvent, MotionSample, PacketSink, StylusSample, TouchMode, TouchPoint, UiEventSink,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DecodedGeometry {
    target_dev_idx: u8,
    width_mm: u32,
    height_mm: u32,
}

#[derive(Default)]
struct RecordingSink {
    packet_count: usize,
    evdev: Vec<DecodedEvdev>,
    evdev_packets: Vec<Vec<DecodedEvdev>>,
    ime: Vec<DecodedIme>,
    geometry: Vec<DecodedGeometry>,
    ui: Vec<DisplayInputEvent>,
}

impl RecordingSink {
    fn clear(&mut self) {
        self.packet_count = 0;
        self.evdev.clear();
        self.evdev_packets.clear();
        self.ime.clear();
        self.geometry.clear();
        self.ui.clear();
    }
}

impl PacketSink for RecordingSink {
    fn send_packet(&mut self, bytes: &[u8]) {
        self.packet_count += 1;
        assert!(bytes.len() >= PACKET_HEADER_BYTES);
        let dev_idx = bytes[0];
        if dev_idx == DEV_GEOMETRY {
            assert_eq!(bytes.len(), GEOMETRY_PACKET_BYTES);
            let target_dev_idx = bytes[1];
            let width_mm = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
            let height_mm = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
            self.geometry.push(DecodedGeometry {
                target_dev_idx,
                width_mm,
                height_mm,
            });
            return;
        }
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
        let mut pkt_events = Vec::with_capacity(count);
        for i in 0..count {
            let off = PACKET_HEADER_BYTES + i * EVENT_SIZE_BYTES;
            let ev_type = u16::from_le_bytes(bytes[off + 16..off + 18].try_into().unwrap());
            let code = u16::from_le_bytes(bytes[off + 18..off + 20].try_into().unwrap());
            let value = i32::from_le_bytes(bytes[off + 20..off + 24].try_into().unwrap());
            let decoded = DecodedEvdev {
                dev_idx,
                ev_type,
                code,
                value,
            };
            pkt_events.push(decoded.clone());
            if ev_type != EV_SYN {
                self.evdev.push(decoded);
            }
        }
        self.evdev_packets.push(pkt_events);
    }
}

impl UiEventSink for RecordingSink {
    fn emit_ui(&mut self, event: DisplayInputEvent) {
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
        engine.set_view_metrics(1000, 2000, 2.0, 320.0, 320.0, &mut ui);
        engine.set_touch_mode(mode, 0, &mut pkts, &mut ui);
        pkts.clear();
        ui.clear();
        Self { engine, pkts, ui }
    }

    fn frame(&mut self, action: i32, time_ms: i64, pts: &[(f32, f32)], index: usize) {
        self.frame_with_cancel(action, time_ms, pts, index, false);
    }

    fn frame_with_cancel(
        &mut self,
        action: i32,
        time_ms: i64,
        pts: &[(f32, f32)],
        index: usize,
        canceled: bool,
    ) {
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
            canceled,
        };
        self.engine
            .process_touch(sample, &mut self.pkts, &mut self.ui);
    }

    fn stylus(&mut self, sample: StylusSample) {
        self.engine
            .process_stylus(sample, &mut self.pkts, &mut self.ui);
    }
}
