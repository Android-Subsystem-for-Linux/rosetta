//! Virtual touchpad MT-B emitter (`DEV_TOUCHPAD`, `event6`, `asl-touchpad`) feeding guest
//! `libinput` directly from both companion-mode phone/tablet touches and captured physical
//! touchpads (`SOURCE_TOUCHPAD`).
//!
//! All contacts are mapped in physical millimeters into a fixed isotropic `[0, 40000]`
//! (`400x400 mm`, `100 units/mm`) surface centered at `(200, 200)` and clamped to `[35, 365]` so
//! both phones and 14.6" tablets fit unclipped while clearing `libinput`'s 32 mm palm edges.

use std::collections::HashMap;

use crate::engine::mouse::emit_button_delta;
use crate::evdev::{
    BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_TOOL_DOUBLETAP, BTN_TOOL_FINGER, BTN_TOOL_QUADTAP,
    BTN_TOOL_QUINTTAP, BTN_TOOL_TRIPLETAP, DEV_REL_MOUSE, DEV_TOUCHPAD, EV_KEY, EvdevBatch,
    MAX_TOUCH_SLOTS,
};
use crate::gesture::Viewport;
use crate::multitouch::MtSlotTracker;
use crate::types::{
    BUTTON_PRIMARY, BUTTON_SECONDARY, BUTTON_TERTIARY, CapturedTouchpadSample,
    MOTION_ACTION_CANCEL, MOTION_ACTION_DOWN, MOTION_ACTION_MOVE, MOTION_ACTION_POINTER_DOWN,
    MOTION_ACTION_POINTER_UP, MOTION_ACTION_UP, MotionAxis, MotionSample, PacketSink, TouchPoint,
};

pub const TOUCHPAD_ABS_MAX: i32 = 40_000;
pub const TOUCHPAD_CENTER_MM: f32 = 200.0;
pub const TOUCHPAD_MIN_MM: f32 = 35.0;
pub const TOUCHPAD_MAX_MM: f32 = 365.0;
pub const TOUCHPAD_UNITS_PER_MM: f32 = 100.0;

/// Assumed physical pad dimensions (mm) when a captured touchpad omits hardware resolution.
const DEFAULT_PAD_WIDTH_MM: f32 = 100.0;
const DEFAULT_PAD_HEIGHT_MM: f32 = 65.0;
const DEFAULT_AXIS_SPAN: f32 = 1000.0;
const CAPTURED_EXTRA_BUTTONS: i32 = BUTTON_SECONDARY | BUTTON_TERTIARY;

/// Distinguishes phone companion surface contacts from captured external touchpad contacts so
/// Android pointer IDs across devices never collide inside the shared 10-slot MT-B table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TouchpadSource {
    Phone,
    Captured(i32),
}

#[derive(Clone, Copy, Debug, Default)]
struct AxisRange {
    min: f32,
    max: f32,
    resolution: f32,
}

impl AxisRange {
    fn units_per_mm(self, fallback_mm: f32) -> f32 {
        if self.resolution.is_finite() && self.resolution > 0.0 {
            return self.resolution;
        }
        let span = self.max - self.min;
        if span.is_finite() && span > 0.0 {
            span / fallback_mm
        } else {
            DEFAULT_AXIS_SPAN / fallback_mm
        }
    }

    fn to_mm_and_size(self, raw: f32, fallback_mm: f32) -> (f32, f32) {
        let upm = self.units_per_mm(fallback_mm);
        let span = self.max - self.min;
        let size_mm = if span.is_finite() && span > 0.0 {
            span / upm
        } else {
            fallback_mm
        };
        ((raw - self.min) / upm, size_mm)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct TouchpadRange {
    x: Option<AxisRange>,
    y: Option<AxisRange>,
}

impl TouchpadRange {
    fn map_point(self, x: f32, y: f32) -> (i32, i32) {
        let (x_mm, w_mm) = self
            .x
            .unwrap_or_default()
            .to_mm_and_size(x, DEFAULT_PAD_WIDTH_MM);
        let (y_mm, h_mm) = self
            .y
            .unwrap_or_default()
            .to_mm_and_size(y, DEFAULT_PAD_HEIGHT_MM);
        (map_axis_mm(x_mm, w_mm), map_axis_mm(y_mm, h_mm))
    }
}

fn map_axis_mm(p_mm: f32, src_size_mm: f32) -> i32 {
    let centered = if p_mm.is_finite() && src_size_mm.is_finite() {
        (TOUCHPAD_CENTER_MM + (p_mm - src_size_mm * 0.5)).clamp(TOUCHPAD_MIN_MM, TOUCHPAD_MAX_MM)
    } else {
        TOUCHPAD_CENTER_MM
    };
    (centered * TOUCHPAD_UNITS_PER_MM)
        .round()
        .clamp(0.0, TOUCHPAD_ABS_MAX as f32) as i32
}

fn tool_key_for_count(count: usize) -> Option<u16> {
    match count {
        0 => None,
        1 => Some(BTN_TOOL_FINGER),
        2 => Some(BTN_TOOL_DOUBLETAP),
        3 => Some(BTN_TOOL_TRIPLETAP),
        4 => Some(BTN_TOOL_QUADTAP),
        _ => Some(BTN_TOOL_QUINTTAP),
    }
}

pub struct TouchpadEmitter {
    slots: MtSlotTracker<(TouchpadSource, i32)>,
    active_tool_key: Option<u16>,
    ranges: HashMap<i32, TouchpadRange>,
    captured_primary_btn: Option<u16>,
    captured_extra_buttons: i32,
}

impl Default for TouchpadEmitter {
    fn default() -> Self {
        Self::new()
    }
}

impl TouchpadEmitter {
    pub fn new() -> Self {
        Self {
            slots: MtSlotTracker::new(),
            active_tool_key: None,
            ranges: HashMap::new(),
            captured_primary_btn: None,
            captured_extra_buttons: 0,
        }
    }

    pub fn register_range(
        &mut self,
        device_id: i32,
        axis: MotionAxis,
        min: f32,
        max: f32,
        resolution: f32,
    ) {
        if !min.is_finite() || !max.is_finite() {
            return;
        }
        let range = AxisRange {
            min,
            max,
            resolution: if resolution.is_finite() {
                resolution
            } else {
                0.0
            },
        };
        let entry = self.ranges.entry(device_id).or_default();
        match axis {
            MotionAxis::X => entry.x = Some(range),
            MotionAxis::Y => entry.y = Some(range),
            MotionAxis::Distance => {}
        }
    }

    pub fn process_phone(
        &mut self,
        sample: MotionSample<'_>,
        viewport: &Viewport,
        packets: &mut dyn PacketSink,
    ) {
        let px_mm_x = viewport.px_per_mm_x();
        let px_mm_y = viewport.px_per_mm_y();
        let src_w_mm = viewport.width.max(1) as f32 / px_mm_x;
        let src_h_mm = viewport.height.max(1) as f32 / px_mm_y;
        self.process_contacts(
            TouchpadSource::Phone,
            sample.action,
            sample.action_index,
            sample.time_ms,
            sample.points,
            sample.canceled,
            |p| {
                (
                    map_axis_mm(p.x / px_mm_x, src_w_mm),
                    map_axis_mm(p.y / px_mm_y, src_h_mm),
                )
            },
            packets,
        );
    }

    pub fn process_captured(
        &mut self,
        sample: CapturedTouchpadSample<'_>,
        packets: &mut dyn PacketSink,
    ) {
        let source = TouchpadSource::Captured(sample.device_id);
        let range = self
            .ranges
            .get(&sample.device_id)
            .copied()
            .unwrap_or_default();
        self.process_contacts(
            source,
            sample.action,
            sample.action_index,
            sample.time_ms,
            sample.points,
            sample.canceled,
            |p| range.map_point(p.x, p.y),
            packets,
        );
        self.sync_captured_buttons(
            source,
            sample.action,
            sample.button_state,
            sample.time_ms,
            packets,
        );
    }

    pub fn cancel_source(&mut self, source: TouchpadSource, ts: i64, packets: &mut dyn PacketSink) {
        self.cancel_where(|(s, _)| s == source, ts, packets);
    }

    pub fn cancel_captured(&mut self, ts: i64, packets: &mut dyn PacketSink) {
        self.cancel_where(
            |(s, _)| matches!(s, TouchpadSource::Captured(_)),
            ts,
            packets,
        );
        self.release_captured_buttons(ts, packets);
    }

    pub fn cancel_all(&mut self, ts: i64, packets: &mut dyn PacketSink) {
        self.cancel_where(|_| true, ts, packets);
        self.release_captured_buttons(ts, packets);
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Shared MT-B emission path needs source tag, sample metadata, mapper, and sink"
    )]
    fn process_contacts(
        &mut self,
        source: TouchpadSource,
        action: i32,
        action_index: usize,
        ts: i64,
        points: &[TouchPoint],
        canceled: bool,
        map_point: impl Fn(TouchPoint) -> (i32, i32),
        packets: &mut dyn PacketSink,
    ) {
        let mut batch = EvdevBatch::new(DEV_TOUCHPAD, points.len() * 4 + 10);
        match action {
            MOTION_ACTION_DOWN | MOTION_ACTION_POINTER_DOWN => {
                if let Some(&p) = points.get(action_index) {
                    let (x, y) = map_point(p);
                    self.slots.down((source, p.id), x, y, ts, &mut batch);
                }
            }
            MOTION_ACTION_MOVE => {
                self.slots.move_contacts(
                    points.iter().map(|&p| {
                        let (x, y) = map_point(p);
                        ((source, p.id), x, y)
                    }),
                    ts,
                    &mut batch,
                );
            }
            MOTION_ACTION_POINTER_UP | MOTION_ACTION_UP => {
                if let Some(&p) = points.get(action_index) {
                    self.slots.up((source, p.id), canceled, ts, &mut batch);
                }
                if action == MOTION_ACTION_UP && self.slots.count_matching(|(s, _)| s == source) > 0
                {
                    self.slots
                        .cancel_matching(|(s, _)| s == source, ts, &mut batch);
                }
            }
            MOTION_ACTION_CANCEL => {
                self.slots
                    .cancel_matching(|(s, _)| s == source, ts, &mut batch);
            }
            _ => return,
        }
        self.sync_tool_key(&mut batch, ts);
        if !batch.is_empty() {
            batch.syn(ts);
            batch.flush(packets);
        }
    }

    fn cancel_where(
        &mut self,
        pred: impl FnMut((TouchpadSource, i32)) -> bool,
        ts: i64,
        packets: &mut dyn PacketSink,
    ) {
        let mut batch = EvdevBatch::new(DEV_TOUCHPAD, MAX_TOUCH_SLOTS * 3 + 4);
        if self.slots.cancel_matching(pred, ts, &mut batch) {
            self.sync_tool_key(&mut batch, ts);
            batch.syn(ts);
            batch.flush(packets);
        }
    }

    fn sync_tool_key(&mut self, batch: &mut EvdevBatch, ts: i64) {
        let next = tool_key_for_count(self.slots.active_count());
        if next != self.active_tool_key {
            if let Some(prev) = self.active_tool_key {
                batch.add(EV_KEY, prev, 0, ts);
            }
            if let Some(curr) = next {
                batch.add(EV_KEY, curr, 1, ts);
            }
            self.active_tool_key = next;
        }
    }

    fn sync_captured_buttons(
        &mut self,
        source: TouchpadSource,
        action: i32,
        button_state: i32,
        ts: i64,
        packets: &mut dyn PacketSink,
    ) {
        let next_buttons = if action == MOTION_ACTION_CANCEL {
            0
        } else {
            button_state
        };
        let mut rel = EvdevBatch::new(DEV_REL_MOUSE, 8);
        let primary_down = (next_buttons & BUTTON_PRIMARY) != 0;
        match (self.captured_primary_btn, primary_down) {
            (None, true) => {
                let btn = match self.slots.count_matching(|(s, _)| s == source) {
                    2 => BTN_RIGHT,
                    3 => BTN_MIDDLE,
                    _ => BTN_LEFT,
                };
                self.captured_primary_btn = Some(btn);
                rel.add(EV_KEY, btn, 1, ts);
            }
            (Some(btn), false) => {
                self.captured_primary_btn = None;
                rel.add(EV_KEY, btn, 0, ts);
            }
            _ => {}
        }
        let next_extra = next_buttons & CAPTURED_EXTRA_BUTTONS;
        if next_extra != self.captured_extra_buttons {
            emit_button_delta(&mut rel, self.captured_extra_buttons, next_extra, ts);
            self.captured_extra_buttons = next_extra;
        }
        if !rel.is_empty() {
            rel.syn(ts);
            rel.flush(packets);
        }
    }

    fn release_captured_buttons(&mut self, ts: i64, packets: &mut dyn PacketSink) {
        let mut rel = EvdevBatch::new(DEV_REL_MOUSE, 6);
        if let Some(btn) = self.captured_primary_btn.take() {
            rel.add(EV_KEY, btn, 0, ts);
        }
        if self.captured_extra_buttons != 0 {
            emit_button_delta(&mut rel, self.captured_extra_buttons, 0, ts);
            self.captured_extra_buttons = 0;
        }
        if !rel.is_empty() {
            rel.syn(ts);
            rel.flush(packets);
        }
    }
}
