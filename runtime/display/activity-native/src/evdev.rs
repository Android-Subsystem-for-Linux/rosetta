//! Linux 64-bit `struct input_event` SEQPACKET framing (`dev_idx 0..=3`), IME commit packet
//! framing (`dev_idx == 0xFE`), backpressure packet queueing, Android `AKEYCODE_*` -> evdev
//! translation, and ASCII fallback.

use std::collections::VecDeque;

pub const PACKET_HEADER_BYTES: usize = 4;
pub const EVENT_SIZE_BYTES: usize = 24;
pub const MAX_EVENTS_PER_PACKET: usize = 255;
pub const MAX_PENDING_PACKETS: usize = 256;
pub const ABS_MAX: i32 = 65_535;
pub const MAX_TOUCH_SLOTS: usize = 10;
pub const WHEEL_HI_RES_STEP: i32 = 120;

// Virtual evdev device indices matching Sentry `vinput` (`/dev/input/event0..3`) and `InputHub`.
pub const DEV_TOUCH: u8 = 0;
pub const DEV_KEYBOARD: u8 = 1;
pub const DEV_REL_MOUSE: u8 = 2;
pub const DEV_ABS_MOUSE: u8 = 3;
pub const DEV_IME_COMMIT: u8 = 0xFE;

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
pub const ABS_MT_SLOT: u16 = 0x2f;
pub const ABS_MT_POSITION_X: u16 = 0x35;
pub const ABS_MT_POSITION_Y: u16 = 0x36;
pub const ABS_MT_TRACKING_ID: u16 = 0x39;

pub const BTN_LEFT: u16 = 0x110;
pub const BTN_RIGHT: u16 = 0x111;
pub const BTN_MIDDLE: u16 = 0x112;
pub const BTN_SIDE: u16 = 0x113;
pub const BTN_EXTRA: u16 = 0x114;
pub const BTN_TOUCH: u16 = 0x14a;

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
        self.buf.extend_from_slice(&sec.to_le_bytes());
        self.buf.extend_from_slice(&usec.to_le_bytes());
        self.buf.extend_from_slice(&ev_type.to_le_bytes());
        self.buf.extend_from_slice(&code.to_le_bytes());
        self.buf.extend_from_slice(&value.to_le_bytes());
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
/// scroll updates (no key, mouse button, touch tracking-id, or IME state transitions) that can be
/// safely dropped under `EAGAIN` backpressure without leaving stuck input state.
pub fn is_droppable_motion_packet(bytes: &[u8]) -> bool {
    if bytes.len() < PACKET_HEADER_BYTES {
        return false;
    }
    let dev_idx = bytes[0];
    if !matches!(dev_idx, DEV_TOUCH | DEV_REL_MOUSE | DEV_ABS_MOUSE) {
        return false;
    }
    let count = usize::from(bytes[1]);
    if count == 0 || bytes.len() != PACKET_HEADER_BYTES + count * EVENT_SIZE_BYTES {
        return false;
    }
    let mut has_motion = false;
    for i in 0..count {
        let off = PACKET_HEADER_BYTES + i * EVENT_SIZE_BYTES;
        let ev_type = u16::from_le_bytes([bytes[off + 16], bytes[off + 17]]);
        let code = u16::from_le_bytes([bytes[off + 18], bytes[off + 19]]);
        match ev_type {
            EV_SYN => {}
            EV_REL => match code {
                REL_X | REL_Y | REL_WHEEL | REL_HWHEEL | REL_WHEEL_HI_RES | REL_HWHEEL_HI_RES => {
                    has_motion = true;
                }
                _ => return false,
            },
            EV_ABS => match code {
                ABS_X | ABS_Y | ABS_MT_SLOT | ABS_MT_POSITION_X | ABS_MT_POSITION_Y => {
                    has_motion = true;
                }
                _ => return false,
            },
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
///
/// Ephemeral motion packets are dropped on `WouldBlock` (or while non-droppable packets are
/// pending, preserving strict FIFO ordering), whereas state transitions (key/button/touch-id/IME)
/// are buffered and flushed when `ALooper` reports `ALOOPER_EVENT_OUTPUT`.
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

/// Encodes a `dev_idx == 0xFE` IME commit packet matching `InputHub::decode_ime_commit_packet`.
pub fn encode_ime_commit_packet(
    preedit: &str,
    commit: &str,
    clear_preedit: bool,
    delete_before: i32,
    delete_after: i32,
) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(20 + preedit.len() + commit.len());
    pkt.extend_from_slice(&[DEV_IME_COMMIT, u8::from(clear_preedit), 0, 0]);
    pkt.extend_from_slice(&delete_before.max(0).to_le_bytes());
    pkt.extend_from_slice(&delete_after.max(0).to_le_bytes());
    pkt.extend_from_slice(&(preedit.len() as u32).to_le_bytes());
    pkt.extend_from_slice(&(commit.len() as u32).to_le_bytes());
    pkt.extend_from_slice(preedit.as_bytes());
    pkt.extend_from_slice(commit.as_bytes());
    pkt
}

/// Resolves an Android key event to a Linux evdev keycode, preferring hardware `scan_code`.
pub fn key_event_to_evdev(scan_code: i32, key_code: i32) -> u16 {
    if (1..=255).contains(&scan_code) {
        return scan_code as u16;
    }
    android_keycode_to_evdev(key_code)
}

/// Maps Android `AKEYCODE_*` constants to Linux evdev keycodes (matches `LinuxInputCodec`).
pub fn android_keycode_to_evdev(key_code: i32) -> u16 {
    match key_code {
        111 => KEY_ESC, // AKEYCODE_ESCAPE
        8 => 2,         // AKEYCODE_1
        9 => 3,         // AKEYCODE_2
        10 => 4,        // AKEYCODE_3
        11 => 5,        // AKEYCODE_4
        12 => 6,        // AKEYCODE_5
        13 => 7,        // AKEYCODE_6
        14 => 8,        // AKEYCODE_7
        15 => 9,        // AKEYCODE_8
        16 => 10,       // AKEYCODE_9
        7 => 11,        // AKEYCODE_0
        69 => 12,       // AKEYCODE_MINUS
        70 => 13,       // AKEYCODE_EQUALS
        67 => KEY_BACKSPACE,
        61 => KEY_TAB,
        45 => 16, // Q
        51 => 17, // W
        33 => 18, // E
        46 => 19, // R
        48 => 20, // T
        53 => 21, // Y
        49 => 22, // U
        37 => 23, // I
        43 => 24, // O
        44 => 25, // P
        71 => 26, // LEFT_BRACKET
        72 => 27, // RIGHT_BRACKET
        66 => KEY_ENTER,
        113 => KEY_LEFTCTRL,
        29 => 30, // A
        47 => 31, // S
        32 => 32, // D
        34 => 33, // F
        35 => 34, // G
        36 => 35, // H
        38 => 36, // J
        39 => 37, // K
        40 => 38, // L
        74 => 39, // SEMICOLON
        75 => 40, // APOSTROPHE
        68 => 41, // GRAVE
        59 => KEY_LEFTSHIFT,
        73 => 43, // BACKSLASH
        54 => 44, // Z
        52 => 45, // X
        31 => 46, // C
        50 => 47, // V
        30 => 48, // B
        42 => 49, // N
        41 => 50, // M
        55 => 51, // COMMA
        56 => 52, // PERIOD
        76 => 53, // SLASH
        60 => 54, // SHIFT_RIGHT
        155 => 55,
        57 => KEY_LEFTALT,
        62 => KEY_SPACE,
        115 => 58, // CAPS_LOCK
        131 => 59, // F1
        132 => 60,
        133 => 61,
        134 => 62,
        135 => 63,
        136 => 64,
        137 => 65,
        138 => 66,
        139 => 67,
        140 => 68, // F10
        143 => 69, // NUM_LOCK
        116 => 70, // SCROLL_LOCK
        141 => 87, // F11
        142 => 88, // F12
        160 => 96, // NUMPAD_ENTER
        114 => 97, // CTRL_RIGHT
        154 => 98, // NUMPAD_DIVIDE
        120 => 99, // SYSRQ
        58 => 100, // ALT_RIGHT
        122 => KEY_HOME,
        19 => KEY_UP,
        92 => KEY_PAGEUP,
        21 => KEY_LEFT,
        22 => KEY_RIGHT,
        123 => KEY_END,
        20 => KEY_DOWN,
        93 => KEY_PAGEDOWN,
        124 => 110, // INSERT
        112 => KEY_DELETE,
        121 => 119, // BREAK
        117 => KEY_LEFTMETA,
        118 => 126, // META_RIGHT
        82 => 139,  // MENU
        _ => 0,
    }
}

const ALPHA_EVDEV: [u16; 26] = [
    30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45,
    21, 44,
];

/// Maps printable ASCII characters to `(evdev_code, shift_required)` for non-IME fallback.
pub fn ascii_to_evdev(ch: char) -> Option<(u16, bool)> {
    match ch {
        'a'..='z' => Some((ALPHA_EVDEV[(ch as u8 - b'a') as usize], false)),
        'A'..='Z' => Some((ALPHA_EVDEV[(ch as u8 - b'A') as usize], true)),
        '1'..='9' => Some((2 + u16::from(ch as u8 - b'1'), false)),
        '0' => Some((11, false)),
        '\n' | '\r' => Some((KEY_ENTER, false)),
        '\t' => Some((KEY_TAB, false)),
        ' ' => Some((KEY_SPACE, false)),
        '-' => Some((12, false)),
        '_' => Some((12, true)),
        '=' => Some((13, false)),
        '+' => Some((13, true)),
        '[' => Some((26, false)),
        '{' => Some((26, true)),
        ']' => Some((27, false)),
        '}' => Some((27, true)),
        ';' => Some((39, false)),
        ':' => Some((39, true)),
        '\'' => Some((40, false)),
        '"' => Some((40, true)),
        '`' => Some((41, false)),
        '~' => Some((41, true)),
        '\\' => Some((43, false)),
        '|' => Some((43, true)),
        ',' => Some((51, false)),
        '<' => Some((51, true)),
        '.' => Some((52, false)),
        '>' => Some((52, true)),
        '/' => Some((53, false)),
        '?' => Some((53, true)),
        '!' => Some((2, true)),
        '@' => Some((3, true)),
        '#' => Some((4, true)),
        '$' => Some((5, true)),
        '%' => Some((6, true)),
        '^' => Some((7, true)),
        '&' => Some((8, true)),
        '*' => Some((9, true)),
        '(' => Some((10, true)),
        ')' => Some((11, true)),
        _ => None,
    }
}
