//! Shared evdev framing for `DEV_STYLUS` (`event4`) and `DEV_GRAPHICS_TABLET` (`event5`).
//!
//! Enforces strict 2-frame pen↔eraser switches (`[BTN_TOOL_PEN=0, SYN_REPORT]` followed by
//! `[BTN_TOOL_RUBBER=1, ABS_*, SYN_REPORT]`) and complete proximity/button release on device
//! switches, hover timeout, cancel, or `release_all`.

use crate::evdev::{
    ABS_DISTANCE, ABS_PRESSURE, ABS_TILT_X, ABS_TILT_Y, ABS_X, ABS_Y, BTN_MIDDLE, BTN_STYLUS,
    BTN_STYLUS2, BTN_TOOL_PEN, BTN_TOOL_RUBBER, BTN_TOUCH, DEV_REL_MOUSE, EV_ABS, EV_KEY, EV_REL,
    EvdevBatch, PRESSURE_MAX, REL_X, REL_Y,
};
use crate::types::{
    BUTTON_SECONDARY, BUTTON_STYLUS_PRIMARY, BUTTON_STYLUS_SECONDARY, BUTTON_TERTIARY,
    MOTION_ACTION_DOWN, MOTION_ACTION_POINTER_DOWN, MOTION_ACTION_POINTER_UP, MOTION_ACTION_UP,
    PacketSink, StylusTool,
};

/// Normalizes multi-pointer combo-digitizer actions relative to the stylus pointer index so a
/// simultaneous palm/finger `POINTER_DOWN`/`POINTER_UP` cannot break an active pen stroke.
pub fn normalize_stylus_action(
    action_masked: i32,
    action_index: usize,
    stylus_ptr_index: usize,
) -> Option<i32> {
    match action_masked {
        MOTION_ACTION_POINTER_DOWN => {
            (action_index == stylus_ptr_index).then_some(MOTION_ACTION_DOWN)
        }
        MOTION_ACTION_POINTER_UP => (action_index == stylus_ptr_index).then_some(MOTION_ACTION_UP),
        _ => Some(action_masked),
    }
}

pub(super) fn normalize_pressure(raw: f32, touching: bool) -> i32 {
    if !touching || !raw.is_finite() || raw <= 0.0 {
        return 0;
    }
    (raw.clamp(0.0, 1.0) * PRESSURE_MAX as f32).round() as i32
}

pub(super) fn decode_stylus_buttons(button_state: i32) -> (bool, bool) {
    let btn1 = (button_state & (BUTTON_STYLUS_PRIMARY | BUTTON_SECONDARY)) != 0;
    let btn2 = (button_state & (BUTTON_STYLUS_SECONDARY | BUTTON_TERTIARY)) != 0;
    (btn1, btn2)
}

pub(super) fn emit_rel_mmb_button(pressed: bool, ts: i64, packets: &mut dyn PacketSink) {
    let mut rel = EvdevBatch::new(DEV_REL_MOUSE, 2);
    rel.add(EV_KEY, BTN_MIDDLE, i32::from(pressed), ts).syn(ts);
    rel.flush(packets);
}

pub(super) fn emit_rel_mmb_delta(rx: i32, ry: i32, ts: i64, packets: &mut dyn PacketSink) {
    if rx == 0 && ry == 0 {
        return;
    }
    let mut rel = EvdevBatch::new(DEV_REL_MOUSE, 3);
    if rx != 0 {
        rel.add(EV_REL, REL_X, rx, ts);
    }
    if ry != 0 {
        rel.add(EV_REL, REL_Y, ry, ts);
    }
    rel.syn(ts);
    rel.flush(packets);
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct StylusFrame {
    pub tool: StylusTool,
    pub touching: bool,
    pub btn1: bool,
    pub btn2: bool,
    pub abs_x: i32,
    pub abs_y: i32,
    pub pressure: i32,
    pub tilt_x: i32,
    pub tilt_y: i32,
    pub distance: i32,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ActiveStylusState {
    pub dev_idx: u8,
    pub frame: StylusFrame,
}

#[derive(Default)]
pub(super) struct StylusEvdevEmitter {
    active: Option<ActiveStylusState>,
}

impl StylusEvdevEmitter {
    pub(super) fn active(&self) -> Option<ActiveStylusState> {
        self.active
    }

    pub(super) fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// Releases `BTN_TOUCH` while staying in proximity (used when entering ExpressKeys MMB drag).
    pub(super) fn lift_tip_if_touching(&mut self, ts: i64, packets: &mut dyn PacketSink) {
        if let Some(ref mut cur) = self.active
            && cur.frame.touching
        {
            let mut batch = EvdevBatch::new(cur.dev_idx, 3);
            batch
                .add(EV_ABS, ABS_PRESSURE, 0, ts)
                .add(EV_KEY, BTN_TOUCH, 0, ts)
                .syn(ts);
            batch.flush(packets);
            cur.frame.touching = false;
            cur.frame.pressure = 0;
        }
    }

    /// Emits a frame on `dev_idx`, performing a strict 2-frame leave+enter switch whenever the
    /// target device (`DEV_STYLUS` ↔ `DEV_GRAPHICS_TABLET`) or tool (`Pen` ↔ `Eraser`) changes.
    pub(super) fn emit_frame(
        &mut self,
        dev_idx: u8,
        frame: StylusFrame,
        ts: i64,
        packets: &mut dyn PacketSink,
    ) {
        if let Some(prev) = self.active
            && (prev.dev_idx != dev_idx || prev.frame.tool != frame.tool)
        {
            emit_proximity_out(prev, ts, packets);
            self.active = None;
        }

        let entering = self.active.is_none();
        let prev = self.active.map(|s| s.frame).unwrap_or_default();

        let mut batch = EvdevBatch::new(dev_idx, 12);
        if entering {
            batch.add(EV_KEY, tool_evdev_code(frame.tool), 1, ts);
        }
        batch.add(EV_ABS, ABS_X, frame.abs_x, ts);
        batch.add(EV_ABS, ABS_Y, frame.abs_y, ts);
        batch.add(EV_ABS, ABS_PRESSURE, frame.pressure, ts);
        batch.add(EV_ABS, ABS_TILT_X, frame.tilt_x, ts);
        batch.add(EV_ABS, ABS_TILT_Y, frame.tilt_y, ts);
        batch.add(EV_ABS, ABS_DISTANCE, frame.distance, ts);

        if prev.touching != frame.touching {
            batch.add(EV_KEY, BTN_TOUCH, i32::from(frame.touching), ts);
        }
        if prev.btn1 != frame.btn1 {
            batch.add(EV_KEY, BTN_STYLUS, i32::from(frame.btn1), ts);
        }
        if prev.btn2 != frame.btn2 {
            batch.add(EV_KEY, BTN_STYLUS2, i32::from(frame.btn2), ts);
        }
        batch.syn(ts);
        batch.flush(packets);

        self.active = Some(ActiveStylusState { dev_idx, frame });
    }

    pub(super) fn leave_proximity(&mut self, ts: i64, packets: &mut dyn PacketSink) {
        if let Some(prev) = self.active.take() {
            emit_proximity_out(prev, ts, packets);
        }
    }
}

fn emit_proximity_out(prev: ActiveStylusState, ts: i64, packets: &mut dyn PacketSink) {
    let mut batch = EvdevBatch::new(prev.dev_idx, 6);
    if prev.frame.touching {
        batch.add(EV_ABS, ABS_PRESSURE, 0, ts);
        batch.add(EV_KEY, BTN_TOUCH, 0, ts);
    }
    if prev.frame.btn1 {
        batch.add(EV_KEY, BTN_STYLUS, 0, ts);
    }
    if prev.frame.btn2 {
        batch.add(EV_KEY, BTN_STYLUS2, 0, ts);
    }
    batch.add(EV_KEY, tool_evdev_code(prev.frame.tool), 0, ts);
    batch.syn(ts);
    batch.flush(packets);
}

fn tool_evdev_code(tool: StylusTool) -> u16 {
    match tool {
        StylusTool::Pen => BTN_TOOL_PEN,
        StylusTool::Eraser => BTN_TOOL_RUBBER,
    }
}
