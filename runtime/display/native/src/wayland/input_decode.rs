//! Decodes 24-byte little-endian Linux `struct input_event` batches produced by
//! `LinuxInputCodec.Batch` on Android into ordered Wayland seat events.
//!
//! Coordinates from `EV_ABS` (`0..=65535`) are already unprojected through `DisplayViewport`
//! on Android and map directly onto `[0.0, 1.0]` of the logical output; no second viewport
//! transform is applied here.

pub const EVENT_SIZE_BYTES: usize = 24;
pub const ABS_MAX: f64 = 65535.0;
pub const MAX_TOUCH_SLOTS: usize = 10;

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

pub const BTN_MOUSE_MIN: u16 = 0x110;
pub const BTN_MOUSE_MAX: u16 = 0x117;
pub const BTN_LEFT: u32 = 0x110;
pub const BTN_RIGHT: u32 = 0x111;
pub const BTN_MIDDLE: u32 = 0x112;

pub const KEY_TAB: u32 = 15;
pub const KEY_F4: u32 = 62;
pub const KEY_F10: u32 = 68;
pub const KEY_F11: u32 = 87;
pub const KEY_UP: u32 = 103;
pub const KEY_LEFT: u32 = 105;
pub const KEY_RIGHT: u32 = 106;
pub const KEY_DOWN: u32 = 108;

#[derive(Clone, Debug, PartialEq)]
pub enum DecodedInput {
    PointerAbs {
        x_norm: f64,
        y_norm: f64,
        time_ms: u32,
    },
    PointerRel {
        dx: f64,
        dy: f64,
        time_ms: u32,
    },
    PointerButton {
        button: u32,
        pressed: bool,
        time_ms: u32,
    },
    PointerScroll {
        /// Wayland vertical v120 delta (positive = scroll down, already inverted from Linux wheel).
        v_120: i32,
        /// Wayland horizontal v120 delta (positive = scroll right).
        h_120: i32,
        time_ms: u32,
    },
    Key {
        evdev_code: u32,
        pressed: bool,
        time_ms: u32,
    },
    TouchDown {
        slot: usize,
        id: i32,
        x_norm: f64,
        y_norm: f64,
        time_ms: u32,
    },
    TouchMotion {
        slot: usize,
        x_norm: f64,
        y_norm: f64,
        time_ms: u32,
    },
    TouchUp {
        slot: usize,
        time_ms: u32,
    },
    TouchCancel,
    TouchFrame,
}

#[derive(Clone, Copy, Default)]
struct SlotTracker {
    active: bool,
    tracking_id: i32,
    x_norm: f64,
    y_norm: f64,
    dirty_pos: bool,
    pending_down: bool,
    pending_up: bool,
    pending_cancel: bool,
}

/// Stateful decoder preserving active multitouch slots and normalized pointer coordinates
/// across consecutive Android input batches.
pub struct InputDecoder {
    abs_x: f64,
    abs_y: f64,
    abs_dirty: bool,
    rel_dx: i32,
    rel_dy: i32,
    wheel_v_120: i32,
    wheel_h_120: i32,
    cur_slot: usize,
    slots: [SlotTracker; MAX_TOUCH_SLOTS],
    pending_keys: Vec<(u16, bool, u32)>,
    last_time_ms: u32,
}

impl Default for InputDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl InputDecoder {
    pub fn new() -> Self {
        Self {
            abs_x: 0.5,
            abs_y: 0.5,
            abs_dirty: false,
            rel_dx: 0,
            rel_dy: 0,
            wheel_v_120: 0,
            wheel_h_120: 0,
            cur_slot: 0,
            slots: [SlotTracker::default(); MAX_TOUCH_SLOTS],
            pending_keys: Vec::new(),
            last_time_ms: 0,
        }
    }

    pub fn decode_batch(&mut self, bytes: &[u8], out: &mut Vec<DecodedInput>) {
        for chunk in bytes.as_chunks::<EVENT_SIZE_BYTES>().0 {
            let sec = i64::from_le_bytes(chunk[0..8].try_into().unwrap());
            let usec = i64::from_le_bytes(chunk[8..16].try_into().unwrap());
            let ev_type = u16::from_le_bytes(chunk[16..18].try_into().unwrap());
            let code = u16::from_le_bytes(chunk[18..20].try_into().unwrap());
            let value = i32::from_le_bytes(chunk[20..24].try_into().unwrap());
            let time_ms = sec
                .saturating_mul(1_000)
                .saturating_add(usec / 1_000)
                .clamp(0, u32::MAX as i64) as u32;
            if time_ms != 0 {
                self.last_time_ms = time_ms;
            }
            self.ingest_record(ev_type, code, value, time_ms, out);
        }
        // Flush trailing events if caller omitted a terminating SYN_REPORT.
        self.flush_syn(self.last_time_ms, out);
    }

    fn ingest_record(
        &mut self,
        ev_type: u16,
        code: u16,
        value: i32,
        time_ms: u32,
        out: &mut Vec<DecodedInput>,
    ) {
        match ev_type {
            EV_SYN if code == SYN_REPORT => self.flush_syn(time_ms, out),
            EV_KEY => self.pending_keys.push((code, value != 0, time_ms)),
            EV_REL => match code {
                REL_X => self.rel_dx = self.rel_dx.saturating_add(value),
                REL_Y => self.rel_dy = self.rel_dy.saturating_add(value),
                // Linux positive wheel = scroll up; Wayland positive vertical axis = scroll down.
                REL_WHEEL_HI_RES => self.wheel_v_120 = self.wheel_v_120.saturating_sub(value),
                REL_WHEEL => {
                    self.wheel_v_120 = self.wheel_v_120.saturating_sub(value.saturating_mul(120));
                }
                // Horizontal axis matches Wayland sign (positive = scroll right).
                REL_HWHEEL_HI_RES => self.wheel_h_120 = self.wheel_h_120.saturating_add(value),
                REL_HWHEEL => {
                    self.wheel_h_120 = self.wheel_h_120.saturating_add(value.saturating_mul(120));
                }
                _ => {}
            },
            EV_ABS => self.ingest_abs(code, value),
            _ => {}
        }
    }

    fn ingest_abs(&mut self, code: u16, value: i32) {
        let norm = (value as f64 / ABS_MAX).clamp(0.0, 1.0);
        match code {
            ABS_X => {
                self.abs_x = norm;
                self.abs_dirty = true;
            }
            ABS_Y => {
                self.abs_y = norm;
                self.abs_dirty = true;
            }
            ABS_MT_SLOT => {
                if (0..MAX_TOUCH_SLOTS as i32).contains(&value) {
                    self.cur_slot = value as usize;
                }
            }
            ABS_MT_POSITION_X => {
                let s = &mut self.slots[self.cur_slot];
                s.x_norm = norm;
                s.dirty_pos = true;
            }
            ABS_MT_POSITION_Y => {
                let s = &mut self.slots[self.cur_slot];
                s.y_norm = norm;
                s.dirty_pos = true;
            }
            ABS_MT_TRACKING_ID => {
                let s = &mut self.slots[self.cur_slot];
                if value == -2 {
                    s.pending_cancel = true;
                    s.pending_down = false;
                    s.pending_up = false;
                } else if value < 0 {
                    s.pending_up = true;
                    s.pending_down = false;
                } else {
                    s.tracking_id = value;
                    s.pending_down = true;
                    s.pending_up = false;
                    s.pending_cancel = false;
                }
            }
            _ => {}
        }
    }

    fn flush_syn(&mut self, time_ms: u32, out: &mut Vec<DecodedInput>) {
        if self.abs_dirty {
            self.abs_dirty = false;
            out.push(DecodedInput::PointerAbs {
                x_norm: self.abs_x,
                y_norm: self.abs_y,
                time_ms,
            });
        }
        if self.rel_dx != 0 || self.rel_dy != 0 {
            out.push(DecodedInput::PointerRel {
                dx: f64::from(self.rel_dx),
                dy: f64::from(self.rel_dy),
                time_ms,
            });
            self.rel_dx = 0;
            self.rel_dy = 0;
        }
        if self.wheel_v_120 != 0 || self.wheel_h_120 != 0 {
            out.push(DecodedInput::PointerScroll {
                v_120: self.wheel_v_120,
                h_120: self.wheel_h_120,
                time_ms,
            });
            self.wheel_v_120 = 0;
            self.wheel_h_120 = 0;
        }
        for (code, pressed, ev_ts) in self.pending_keys.drain(..) {
            let ts = if ev_ts != 0 { ev_ts } else { time_ms };
            if (BTN_MOUSE_MIN..=BTN_MOUSE_MAX).contains(&code) {
                out.push(DecodedInput::PointerButton {
                    button: u32::from(code),
                    pressed,
                    time_ms: ts,
                });
            } else {
                out.push(DecodedInput::Key {
                    evdev_code: u32::from(code),
                    pressed,
                    time_ms: ts,
                });
            }
        }
        self.flush_touch(time_ms, out);
    }

    fn flush_touch(&mut self, time_ms: u32, out: &mut Vec<DecodedInput>) {
        let mut any_cancel = false;
        let mut any_touch = false;
        for (idx, s) in self.slots.iter_mut().enumerate() {
            if s.pending_cancel {
                s.pending_cancel = false;
                s.active = false;
                s.dirty_pos = false;
                any_cancel = true;
                continue;
            }
            if s.pending_down {
                s.pending_down = false;
                s.active = true;
                s.dirty_pos = false;
                out.push(DecodedInput::TouchDown {
                    slot: idx,
                    id: s.tracking_id,
                    x_norm: s.x_norm,
                    y_norm: s.y_norm,
                    time_ms,
                });
                any_touch = true;
            } else if s.pending_up {
                s.pending_up = false;
                s.dirty_pos = false;
                if s.active {
                    s.active = false;
                    out.push(DecodedInput::TouchUp { slot: idx, time_ms });
                    any_touch = true;
                }
            } else if s.active && s.dirty_pos {
                s.dirty_pos = false;
                out.push(DecodedInput::TouchMotion {
                    slot: idx,
                    x_norm: s.x_norm,
                    y_norm: s.y_norm,
                    time_ms,
                });
                any_touch = true;
            }
        }
        if any_cancel {
            for s in &mut self.slots {
                s.active = false;
                s.dirty_pos = false;
            }
            out.push(DecodedInput::TouchCancel);
        } else if any_touch {
            out.push(DecodedInput::TouchFrame);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_ev(buf: &mut Vec<u8>, ev_type: u16, code: u16, value: i32, time_ms: u64) {
        let sec = (time_ms / 1_000) as i64;
        let usec = ((time_ms % 1_000) * 1_000) as i64;
        buf.extend_from_slice(&sec.to_le_bytes());
        buf.extend_from_slice(&usec.to_le_bytes());
        buf.extend_from_slice(&ev_type.to_le_bytes());
        buf.extend_from_slice(&code.to_le_bytes());
        buf.extend_from_slice(&value.to_le_bytes());
    }

    #[test]
    fn decodes_wheel_inversion_and_ascii_key_sequence() {
        let mut raw = Vec::new();
        push_ev(&mut raw, EV_REL, REL_WHEEL_HI_RES, 120, 100);
        push_ev(&mut raw, EV_REL, REL_HWHEEL_HI_RES, 60, 100);
        push_ev(&mut raw, EV_SYN, SYN_REPORT, 0, 100);
        // Shift down, A down, A up, Shift up (mirrors sendAsciiText("A"))
        push_ev(&mut raw, EV_KEY, 42, 1, 101);
        push_ev(&mut raw, EV_SYN, SYN_REPORT, 0, 101);
        push_ev(&mut raw, EV_KEY, 30, 1, 101);
        push_ev(&mut raw, EV_SYN, SYN_REPORT, 0, 101);
        push_ev(&mut raw, EV_KEY, 30, 0, 101);
        push_ev(&mut raw, EV_SYN, SYN_REPORT, 0, 101);
        push_ev(&mut raw, EV_KEY, 42, 0, 101);
        push_ev(&mut raw, EV_SYN, SYN_REPORT, 0, 101);

        let mut dec = InputDecoder::new();
        let mut out = Vec::new();
        dec.decode_batch(&raw, &mut out);
        assert_eq!(
            out,
            vec![
                DecodedInput::PointerScroll {
                    v_120: -120,
                    h_120: 60,
                    time_ms: 100,
                },
                DecodedInput::Key {
                    evdev_code: 42,
                    pressed: true,
                    time_ms: 101,
                },
                DecodedInput::Key {
                    evdev_code: 30,
                    pressed: true,
                    time_ms: 101,
                },
                DecodedInput::Key {
                    evdev_code: 30,
                    pressed: false,
                    time_ms: 101,
                },
                DecodedInput::Key {
                    evdev_code: 42,
                    pressed: false,
                    time_ms: 101,
                },
            ]
        );
    }

    #[test]
    fn decodes_touch_cancel_tracking_id_minus_two() {
        let mut raw = Vec::new();
        push_ev(&mut raw, EV_ABS, ABS_MT_SLOT, 0, 50);
        push_ev(&mut raw, EV_ABS, ABS_MT_TRACKING_ID, 7, 50);
        push_ev(&mut raw, EV_ABS, ABS_MT_POSITION_X, 32768, 50);
        push_ev(&mut raw, EV_ABS, ABS_MT_POSITION_Y, 65535, 50);
        push_ev(&mut raw, EV_SYN, SYN_REPORT, 0, 50);
        push_ev(&mut raw, EV_ABS, ABS_MT_SLOT, 0, 60);
        push_ev(&mut raw, EV_ABS, ABS_MT_TRACKING_ID, -2, 60);
        push_ev(&mut raw, EV_SYN, SYN_REPORT, 0, 60);

        let mut dec = InputDecoder::new();
        let mut out = Vec::new();
        dec.decode_batch(&raw, &mut out);
        assert!(matches!(out[0], DecodedInput::TouchDown { id: 7, .. }));
        assert_eq!(out[1], DecodedInput::TouchFrame);
        assert_eq!(out[2], DecodedInput::TouchCancel);
    }
}
