//! Linux 64-bit `struct input_event` SEQPACKET framing (`dev_idx 0..=6`), IME commit packet
//! framing (`dev_idx == 0xFE`), per-device physical geometry framing (`dev_idx == 0xFF`),
//! backpressure packet queueing, and keycode translation.

mod keycodes;

use std::collections::VecDeque;

pub use asl_abi_input::{
    ABS_MAX, DEV_ABS_MOUSE, DEV_GEOMETRY, DEV_GRAPHICS_TABLET, DEV_IME_COMMIT, DEV_KEYBOARD,
    DEV_REL_MOUSE, DEV_STYLUS, DEV_TOUCH, DEV_TOUCHPAD, DISTANCE_MAX, EVENT_SIZE_BYTES,
    GEOMETRY_PACKET_BYTES, GeometryPacket, IME_FLAG_CLEAR_PREEDIT, IME_HEADER_BYTES,
    ImeCommitHeader, InputEventWire, InputPacketHeader, MAX_EVENTS_PER_PACKET, MAX_TOUCH_SLOTS,
    NUM_DEVICES, PACKET_HEADER_BYTES, PRESSURE_MAX, TILT_MAX,
};
pub use keycodes::{android_keycode_to_evdev, ascii_to_evdev, key_event_to_evdev};
use zerocopy::{FromBytes, IntoBytes};

use crate::types::InputDevice;

pub const MAX_PENDING_PACKETS: usize = 256;
pub const WHEEL_HI_RES_STEP: i32 = 120;

pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_REL: u16 = 0x02;
pub const EV_ABS: u16 = 0x03;

pub const SYN_REPORT: u16 = 0x00;

pub const REL_X: u16 = 0x00;
pub const REL_Y: u16 = 0x01;
pub const REL_HWHEEL: u16 = 0x06;
pub const REL_WHEEL: u16 = 0x08;
pub const REL_WHEEL_HI_RES: u16 = 0x0b;
pub const REL_HWHEEL_HI_RES: u16 = 0x0c;

pub const ABS_X: u16 = 0x00;
pub const ABS_Y: u16 = 0x01;
pub const ABS_PRESSURE: u16 = 0x18;
pub const ABS_DISTANCE: u16 = 0x19;
pub const ABS_TILT_X: u16 = 0x1a;
pub const ABS_TILT_Y: u16 = 0x1b;
pub const ABS_MT_SLOT: u16 = 0x2f;
pub const ABS_MT_POSITION_X: u16 = 0x35;
pub const ABS_MT_POSITION_Y: u16 = 0x36;
pub const ABS_MT_TOOL_TYPE: u16 = 0x37;
pub const ABS_MT_TRACKING_ID: u16 = 0x39;

pub const MT_TOOL_FINGER: i32 = 0;
/// Retagging a live contact as a palm makes `libinput` emit a touch cancel instead of a touch up.
pub const MT_TOOL_PALM: i32 = 2;

pub const BTN_LEFT: u16 = 0x110;
pub const BTN_RIGHT: u16 = 0x111;
pub const BTN_MIDDLE: u16 = 0x112;
pub const BTN_SIDE: u16 = 0x113;
pub const BTN_EXTRA: u16 = 0x114;
pub const BTN_TOOL_PEN: u16 = 0x140;
pub const BTN_TOOL_RUBBER: u16 = 0x141;
pub const BTN_TOOL_FINGER: u16 = 0x145;
pub const BTN_TOOL_QUINTTAP: u16 = 0x148;
pub const BTN_TOUCH: u16 = 0x14a;
pub const BTN_STYLUS: u16 = 0x14b;
pub const BTN_STYLUS2: u16 = 0x14c;
pub const BTN_TOOL_DOUBLETAP: u16 = 0x14d;
pub const BTN_TOOL_TRIPLETAP: u16 = 0x14e;
pub const BTN_TOOL_QUADTAP: u16 = 0x14f;

pub const KEY_ESC: u16 = 1;
pub const KEY_BACKSPACE: u16 = 14;
pub const KEY_TAB: u16 = 15;
pub const KEY_ENTER: u16 = 28;
pub const KEY_LEFTCTRL: u16 = 29;
pub const KEY_LEFTSHIFT: u16 = 42;
pub const KEY_V: u16 = 47;
pub const KEY_LEFTALT: u16 = 56;
pub const KEY_SPACE: u16 = 57;
pub const KEY_HOME: u16 = 102;
pub const KEY_UP: u16 = 103;
pub const KEY_PAGEUP: u16 = 104;
pub const KEY_LEFT: u16 = 105;
pub const KEY_RIGHT: u16 = 106;
pub const KEY_END: u16 = 107;
pub const KEY_DOWN: u16 = 108;
pub const KEY_PAGEDOWN: u16 = 109;
pub const KEY_DELETE: u16 = 111;
pub const KEY_LEFTMETA: u16 = 125;

impl InputDevice {
    pub const fn to_dev_idx(self) -> u8 {
        match self {
            Self::Touch => DEV_TOUCH,
            Self::Keyboard => DEV_KEYBOARD,
            Self::RelMouse => DEV_REL_MOUSE,
            Self::AbsMouse => DEV_ABS_MOUSE,
            Self::Stylus => DEV_STYLUS,
            Self::GraphicsTablet => DEV_GRAPHICS_TABLET,
        }
    }
}

/// Accumulator for a single device-tagged `SOCK_SEQPACKET` evdev batch.
pub struct EvdevBatch {
    dev_idx: u8,
    count: usize,
    buf: Vec<u8>,
}

impl EvdevBatch {
    pub fn new(dev_idx: u8, cap_events: usize) -> Self {
        let cap = cap_events.min(MAX_EVENTS_PER_PACKET);
        let mut buf = Vec::with_capacity(PACKET_HEADER_BYTES + cap * EVENT_SIZE_BYTES);
        buf.extend_from_slice(&[dev_idx, 0, 0, 0]);
        Self {
            dev_idx,
            count: 0,
            buf,
        }
    }

    pub fn device_idx(&self) -> u8 {
        self.dev_idx
    }

    pub fn event_count(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Flushes the current batch if appending `incoming` more events would exceed the single-packet
    /// 255-event header limit, keeping atomic event groups (e.g. key + `SYN_REPORT`) intact.
    pub fn flush_if_full(&mut self, incoming: usize, sink: &mut dyn crate::types::PacketSink) {
        if self.count > 0 && self.count + incoming > MAX_EVENTS_PER_PACKET {
            self.flush(sink);
        }
    }

    pub fn add(&mut self, ev_type: u16, code: u16, value: i32, time_ms: i64) -> &mut Self {
        let (sec, usec) = if time_ms > 0 {
            (time_ms / 1_000, (time_ms % 1_000) * 1_000)
        } else {
            (0i64, 0i64)
        };
        let ev = InputEventWire {
            sec,
            usec,
            ev_type,
            code,
            value,
        };
        self.buf.extend_from_slice(ev.as_bytes());
        self.count += 1;
        self
    }

    pub fn syn(&mut self, time_ms: i64) -> &mut Self {
        self.add(EV_SYN, SYN_REPORT, 0, time_ms)
    }

    pub fn flush(&mut self, sink: &mut dyn crate::types::PacketSink) {
        if self.count == 0 {
            return;
        }
        if self.count <= MAX_EVENTS_PER_PACKET {
            self.buf[1] = self.count as u8;
            sink.send_packet(&self.buf);
        } else {
            let max_chunk_bytes = MAX_EVENTS_PER_PACKET * EVENT_SIZE_BYTES;
            let mut pkt = Vec::with_capacity(PACKET_HEADER_BYTES + max_chunk_bytes);
            for chunk in self.buf[PACKET_HEADER_BYTES..].chunks(max_chunk_bytes) {
                let events = chunk.len() / EVENT_SIZE_BYTES;
                pkt.clear();
                pkt.extend_from_slice(&[self.dev_idx, events as u8, 0, 0]);
                pkt.extend_from_slice(chunk);
                sink.send_packet(&pkt);
            }
        }
        self.buf.truncate(PACKET_HEADER_BYTES);
        self.buf[1] = 0;
        self.count = 0;
    }
}

/// Returns `true` iff `bytes` is a valid evdev batch containing exclusively ephemeral motion or
/// scroll updates (no key, mouse button, stylus tool/tip/barrel button, touch tracking-id,
/// geometry, or IME state transitions) that can be safely dropped under `EAGAIN` backpressure.
pub fn is_droppable_motion_packet(bytes: &[u8]) -> bool {
    let Ok((hdr, mut rest)) = InputPacketHeader::read_from_prefix(bytes) else {
        return false;
    };
    if !matches!(
        hdr.dev_idx,
        DEV_TOUCH | DEV_REL_MOUSE | DEV_ABS_MOUSE | DEV_STYLUS | DEV_GRAPHICS_TABLET | DEV_TOUCHPAD
    ) {
        return false;
    }
    let count = usize::from(hdr.count);
    if count == 0 || rest.len() != count * EVENT_SIZE_BYTES {
        return false;
    }
    let mut has_motion = false;
    for _ in 0..count {
        let Ok((ev, next)) = InputEventWire::read_from_prefix(rest) else {
            return false;
        };
        rest = next;
        match ev.ev_type {
            EV_SYN => {}
            EV_REL if hdr.dev_idx == DEV_REL_MOUSE => match ev.code {
                REL_X | REL_Y | REL_WHEEL | REL_HWHEEL | REL_WHEEL_HI_RES | REL_HWHEEL_HI_RES => {
                    has_motion = true;
                }
                _ => return false,
            },
            EV_ABS => {
                let droppable_abs = match hdr.dev_idx {
                    DEV_TOUCH | DEV_TOUCHPAD => matches!(
                        ev.code,
                        ABS_X | ABS_Y | ABS_MT_SLOT | ABS_MT_POSITION_X | ABS_MT_POSITION_Y
                    ),
                    DEV_ABS_MOUSE => matches!(ev.code, ABS_X | ABS_Y),
                    DEV_STYLUS | DEV_GRAPHICS_TABLET => matches!(
                        ev.code,
                        ABS_X | ABS_Y | ABS_PRESSURE | ABS_DISTANCE | ABS_TILT_X | ABS_TILT_Y
                    ),
                    _ => false,
                };
                if !droppable_abs {
                    return false;
                }
                has_motion = true;
            }
            _ => return false,
        }
    }
    has_motion
}

/// Result of a single non-blocking `SOCK_SEQPACKET` send attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendOutcome {
    Sent,
    WouldBlock,
    TooLarge,
    Fatal,
}

/// Follow-up action for the owning `ALooper` channel after a send or flush step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueEffect {
    Idle,
    NeedsWriteWatch,
    DetachDeadFd,
}

/// Bounded FIFO backpressure queue for non-droppable input packets.
#[derive(Default)]
pub struct OutboundPacketQueue {
    pending: VecDeque<Vec<u8>>,
}

impl OutboundPacketQueue {
    pub fn new() -> Self {
        Self {
            pending: VecDeque::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.pending.len()
    }

    pub fn clear(&mut self) {
        self.pending.clear();
    }

    pub fn send_with(
        &mut self,
        bytes: &[u8],
        allow_queue: bool,
        mut try_send: impl FnMut(&[u8]) -> SendOutcome,
    ) -> QueueEffect {
        if !self.pending.is_empty() {
            match self.flush_with(&mut try_send) {
                QueueEffect::Idle => {}
                QueueEffect::DetachDeadFd => return QueueEffect::DetachDeadFd,
                QueueEffect::NeedsWriteWatch => {
                    if allow_queue && !is_droppable_motion_packet(bytes) {
                        self.push_bounded(bytes);
                    }
                    return QueueEffect::NeedsWriteWatch;
                }
            }
        }

        match try_send(bytes) {
            SendOutcome::Sent | SendOutcome::TooLarge => QueueEffect::Idle,
            SendOutcome::WouldBlock => {
                if allow_queue && !is_droppable_motion_packet(bytes) {
                    self.push_bounded(bytes);
                    QueueEffect::NeedsWriteWatch
                } else {
                    QueueEffect::Idle
                }
            }
            SendOutcome::Fatal => {
                self.pending.clear();
                QueueEffect::DetachDeadFd
            }
        }
    }

    pub fn flush_with(&mut self, mut try_send: impl FnMut(&[u8]) -> SendOutcome) -> QueueEffect {
        while let Some(front) = self.pending.front() {
            match try_send(front) {
                SendOutcome::Sent | SendOutcome::TooLarge => {
                    self.pending.pop_front();
                }
                SendOutcome::WouldBlock => return QueueEffect::NeedsWriteWatch,
                SendOutcome::Fatal => {
                    self.pending.clear();
                    return QueueEffect::DetachDeadFd;
                }
            }
        }
        QueueEffect::Idle
    }

    fn push_bounded(&mut self, bytes: &[u8]) {
        if self.pending.len() >= MAX_PENDING_PACKETS {
            self.pending.pop_front();
            log::warn!(
                "display input channel pending queue full ({MAX_PENDING_PACKETS}); \
                 evicting oldest queued state packet"
            );
        }
        self.pending.push_back(bytes.to_vec());
    }
}

/// Encodes a per-device `dev_idx == 0xFF` physical geometry packet (`12 B`).
pub fn encode_geometry_packet(
    target_dev_idx: u8,
    width_mm: u32,
    height_mm: u32,
) -> [u8; GEOMETRY_PACKET_BYTES] {
    let pkt = GeometryPacket::new(target_dev_idx, width_mm, height_mm);
    let mut out = [0u8; GEOMETRY_PACKET_BYTES];
    out.copy_from_slice(pkt.as_bytes());
    out
}

/// Encodes a `dev_idx == 0xFE` IME commit packet matching `InputHub::decode_ime_commit_packet`.
pub fn encode_ime_commit_packet(
    preedit: &str,
    commit: &str,
    clear_preedit: bool,
    delete_before: i32,
    delete_after: i32,
) -> Vec<u8> {
    let hdr = ImeCommitHeader {
        dev_idx: DEV_IME_COMMIT,
        flags: if clear_preedit {
            IME_FLAG_CLEAR_PREEDIT
        } else {
            0
        },
        reserved: [0; 2],
        delete_before: delete_before.max(0),
        delete_after: delete_after.max(0),
        preedit_len: preedit.len() as u32,
        commit_len: commit.len() as u32,
    };
    let mut pkt = Vec::with_capacity(IME_HEADER_BYTES + preedit.len() + commit.len());
    pkt.extend_from_slice(hdr.as_bytes());
    pkt.extend_from_slice(preedit.as_bytes());
    pkt.extend_from_slice(commit.as_bytes());
    pkt
}
