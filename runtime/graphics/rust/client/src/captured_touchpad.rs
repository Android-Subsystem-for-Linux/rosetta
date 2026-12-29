//! Pointer-capture touchpad tracker (`SOURCE_TOUCHPAD && !SOURCE_MOUSE_RELATIVE`).
//!
//! When Android pointer capture is active on the display view, external/laptop touchpads deliver
//! absolute finger coordinates in the hardware touchpad's `MotionRange` rather than relative
//! mouse deltas. This tracker uses lazily registered per-`device_id` `MotionRange` bounds to
//! convert contacts into physical-mm relative cursor deltas (sharing `CursorKinematics`),
//! clickpad buttons, taps, and 2-finger scrolling on `DEV_REL_MOUSE`.

use std::collections::HashMap;

use crate::engine::mouse::emit_button_delta;
use crate::evdev::{
    BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, DEV_REL_MOUSE, EV_KEY, EV_REL, EvdevBatch, REL_X, REL_Y,
    WHEEL_HI_RES_STEP,
};
use crate::gesture::centroid;
use crate::pointer::curve::CursorKinematics;
use crate::pointer::{DEADZONE_MM, TWO_FINGER_SCROLL_THRESHOLD_MM};
use crate::types::{
    CapturedTouchpadSample, MOTION_ACTION_BUTTON_PRESS, MOTION_ACTION_BUTTON_RELEASE,
    MOTION_ACTION_CANCEL, MOTION_ACTION_DOWN, MOTION_ACTION_MOVE, MOTION_ACTION_POINTER_DOWN,
    MOTION_ACTION_POINTER_UP, MOTION_ACTION_UP, MotionAxis, PacketSink, TouchPoint,
};

const TAP_TIMEOUT_MS: i64 = 260;
const TWO_FINGER_TAP_TIMEOUT_MS: i64 = 280;
const THREE_FINGER_TAP_TIMEOUT_MS: i64 = 320;
const SCROLL_MM_PER_NOTCH: f32 = 4.2;

/// Assumed physical pad dimensions (mm) when a touchpad's `MotionRange` omits hardware resolution.
const DEFAULT_PAD_WIDTH_MM: f32 = 100.0;
const DEFAULT_PAD_HEIGHT_MM: f32 = 65.0;
const DEFAULT_AXIS_SPAN: f32 = 1000.0;

#[derive(Clone, Copy, Debug)]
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
}

#[derive(Clone, Copy, Debug, Default)]
struct TouchpadRange {
    x: Option<AxisRange>,
    y: Option<AxisRange>,
}

impl TouchpadRange {
    fn delta_mm(self, dx: f32, dy: f32) -> (f32, f32) {
        let upm_x = self
            .x
            .map_or(DEFAULT_AXIS_SPAN / DEFAULT_PAD_WIDTH_MM, |r| {
                r.units_per_mm(DEFAULT_PAD_WIDTH_MM)
            });
        let upm_y = self
            .y
            .map_or(DEFAULT_AXIS_SPAN / DEFAULT_PAD_HEIGHT_MM, |r| {
                r.units_per_mm(DEFAULT_PAD_HEIGHT_MM)
            });
        (dx / upm_x, dy / upm_y)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PadPhase {
    Idle,
    OnePending,
    OneMoving,
    TwoPending,
    TwoScrolling,
    ThreePending,
    WaitAllUp,
}

pub struct CapturedTouchpadTracker {
    ranges: HashMap<i32, TouchpadRange>,
    phase: PadPhase,
    kinematics: CursorKinematics,
    last_buttons: i32,
    had_button_in_gesture: bool,
    primary_id: Option<i32>,
    down_time: i64,
    start_x: f32,
    start_y: f32,
    last_x: f32,
    last_y: f32,
    two_start_cx: f32,
    two_start_cy: f32,
    two_last_cx: f32,
    two_last_cy: f32,
    scroll_accum_x: f32,
    scroll_accum_y: f32,
}

impl Default for CapturedTouchpadTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl CapturedTouchpadTracker {
    pub fn new() -> Self {
        Self {
            ranges: HashMap::new(),
            phase: PadPhase::Idle,
            kinematics: CursorKinematics::new(),
            last_buttons: 0,
            had_button_in_gesture: false,
            primary_id: None,
            down_time: 0,
            start_x: 0.0,
            start_y: 0.0,
            last_x: 0.0,
            last_y: 0.0,
            two_start_cx: 0.0,
            two_start_cy: 0.0,
            two_last_cx: 0.0,
            two_last_cy: 0.0,
            scroll_accum_x: 0.0,
            scroll_accum_y: 0.0,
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

    /// Processes a captured touchpad sample, emitting relative motion/buttons on `DEV_REL_MOUSE`
    /// and returning any hi-res `(v, h)` 2-finger scroll delta.
    pub fn process(
        &mut self,
        sample: CapturedTouchpadSample<'_>,
        sensitivity: f32,
        natural_scroll: bool,
        packets: &mut dyn PacketSink,
    ) -> Option<(i32, i32)> {
        let range = self
            .ranges
            .get(&sample.device_id)
            .copied()
            .unwrap_or_default();
        let ts = sample.time_ms;
        let mut batch = EvdevBatch::new(DEV_REL_MOUSE, 12);

        let next_buttons = if sample.action == MOTION_ACTION_CANCEL {
            0
        } else {
            sample.button_state
        };
        if next_buttons != 0 {
            self.had_button_in_gesture = true;
        }
        if next_buttons != self.last_buttons {
            emit_button_delta(&mut batch, self.last_buttons, next_buttons, ts);
            self.last_buttons = next_buttons;
        }

        let mut scroll_delta = None;
        match sample.action {
            MOTION_ACTION_DOWN => self.on_down(sample.points, ts, next_buttons),
            MOTION_ACTION_POINTER_DOWN => self.on_pointer_down(sample.points, ts),
            MOTION_ACTION_MOVE => {
                scroll_delta = self.on_move(
                    sample.points,
                    ts,
                    range,
                    sensitivity,
                    natural_scroll,
                    &mut batch,
                );
            }
            MOTION_ACTION_POINTER_UP => {
                self.on_pointer_up(sample.points, sample.action_index, sample.canceled);
            }
            MOTION_ACTION_UP => self.on_up(ts, sample.canceled, &mut batch),
            MOTION_ACTION_CANCEL => self.reset_gesture(),
            MOTION_ACTION_BUTTON_PRESS | MOTION_ACTION_BUTTON_RELEASE => {}
            _ => {}
        }

        if !batch.is_empty() {
            batch.syn(ts);
            batch.flush(packets);
        }
        scroll_delta
    }

    pub fn release_all(&mut self, ts: i64, packets: &mut dyn PacketSink) {
        if self.last_buttons != 0 {
            let mut batch = EvdevBatch::new(DEV_REL_MOUSE, 8);
            emit_button_delta(&mut batch, self.last_buttons, 0, ts);
            self.last_buttons = 0;
            if !batch.is_empty() {
                batch.syn(ts);
                batch.flush(packets);
            }
        }
        self.reset_gesture();
    }

    fn on_down(&mut self, points: &[TouchPoint], ts: i64, buttons: i32) {
        let Some(&p) = points.first() else {
            return;
        };
        self.phase = PadPhase::OnePending;
        self.primary_id = Some(p.id);
        self.down_time = ts;
        self.had_button_in_gesture = buttons != 0;
        self.start_x = p.x;
        self.start_y = p.y;
        self.last_x = p.x;
        self.last_y = p.y;
        self.kinematics.reset_all();
        self.kinematics.anchor_time(ts);
        self.scroll_accum_x = 0.0;
        self.scroll_accum_y = 0.0;
    }

    fn on_pointer_down(&mut self, points: &[TouchPoint], ts: i64) {
        if self.phase == PadPhase::WaitAllUp {
            return;
        }
        if points.len() >= 3 {
            self.phase = if matches!(self.phase, PadPhase::OnePending | PadPhase::TwoPending) {
                let (cx, cy) = centroid(points, None);
                self.down_time = ts;
                self.two_start_cx = cx;
                self.two_start_cy = cy;
                PadPhase::ThreePending
            } else {
                PadPhase::WaitAllUp
            };
            return;
        }
        let (cx, cy) = centroid(points, None);
        self.phase = PadPhase::TwoPending;
        self.down_time = ts;
        self.two_start_cx = cx;
        self.two_start_cy = cy;
        self.two_last_cx = cx;
        self.two_last_cy = cy;
        self.scroll_accum_x = 0.0;
        self.scroll_accum_y = 0.0;
    }

    fn on_move(
        &mut self,
        points: &[TouchPoint],
        ts: i64,
        range: TouchpadRange,
        sensitivity: f32,
        natural_scroll: bool,
        batch: &mut EvdevBatch,
    ) -> Option<(i32, i32)> {
        match self.phase {
            PadPhase::OnePending => {
                let p = self.find_primary(points)?;
                let (dx_mm, dy_mm) = range.delta_mm(p.x - self.start_x, p.y - self.start_y);
                if dx_mm.hypot(dy_mm) > DEADZONE_MM {
                    self.phase = PadPhase::OneMoving;
                    self.last_x = p.x;
                    self.last_y = p.y;
                    self.kinematics.anchor_time(ts);
                }
                None
            }
            PadPhase::OneMoving => {
                let p = self.find_primary(points)?;
                let (dx_mm, dy_mm) = range.delta_mm(p.x - self.last_x, p.y - self.last_y);
                self.last_x = p.x;
                self.last_y = p.y;
                let (rx, ry) = self.kinematics.step_mm(dx_mm, dy_mm, ts, sensitivity, 1.0);
                if rx != 0 {
                    batch.add(EV_REL, REL_X, rx, ts);
                }
                if ry != 0 {
                    batch.add(EV_REL, REL_Y, ry, ts);
                }
                None
            }
            PadPhase::TwoPending => {
                if points.len() >= 2 {
                    let (cx, cy) = centroid(points, None);
                    let (dx_mm, dy_mm) =
                        range.delta_mm(cx - self.two_start_cx, cy - self.two_start_cy);
                    if dx_mm.hypot(dy_mm) > TWO_FINGER_SCROLL_THRESHOLD_MM {
                        self.phase = PadPhase::TwoScrolling;
                        self.two_last_cx = cx;
                        self.two_last_cy = cy;
                    }
                } else if let Some(p) = points.first() {
                    let (dx_mm, dy_mm) =
                        range.delta_mm(p.x - self.two_start_cx, p.y - self.two_start_cy);
                    if dx_mm.hypot(dy_mm) > DEADZONE_MM {
                        self.phase = PadPhase::WaitAllUp;
                    }
                }
                None
            }
            PadPhase::TwoScrolling if points.len() >= 2 => {
                self.step_scroll(points, range, natural_scroll)
            }
            PadPhase::ThreePending if points.len() >= 3 => {
                let (cx, cy) = centroid(points, None);
                let (dx_mm, dy_mm) = range.delta_mm(cx - self.two_start_cx, cy - self.two_start_cy);
                if dx_mm.hypot(dy_mm) > DEADZONE_MM {
                    self.phase = PadPhase::WaitAllUp;
                }
                None
            }
            _ => None,
        }
    }

    fn step_scroll(
        &mut self,
        points: &[TouchPoint],
        range: TouchpadRange,
        natural_scroll: bool,
    ) -> Option<(i32, i32)> {
        let (cx, cy) = centroid(points, None);
        let (dx_mm, dy_mm) = range.delta_mm(cx - self.two_last_cx, cy - self.two_last_cy);
        self.two_last_cx = cx;
        self.two_last_cy = cy;

        let dir = if natural_scroll { 1.0 } else { -1.0 };
        self.scroll_accum_x += dx_mm * dir;
        self.scroll_accum_y += dy_mm * dir;
        let hi_res_per_mm = WHEEL_HI_RES_STEP as f32 / SCROLL_MM_PER_NOTCH;
        let step_v = (self.scroll_accum_y * hi_res_per_mm) as i32;
        let step_h = (-self.scroll_accum_x * hi_res_per_mm) as i32;
        if step_v != 0 {
            self.scroll_accum_y -= step_v as f32 / hi_res_per_mm;
        }
        if step_h != 0 {
            self.scroll_accum_x += step_h as f32 / hi_res_per_mm;
        }
        (step_v != 0 || step_h != 0).then_some((step_v, step_h))
    }

    fn on_pointer_up(&mut self, points: &[TouchPoint], action_index: usize, canceled: bool) {
        let remaining = points.len().saturating_sub(1);
        match self.phase {
            PadPhase::OnePending | PadPhase::OneMoving => {
                if points.get(action_index).map(|p| p.id) == self.primary_id {
                    self.phase = PadPhase::WaitAllUp;
                }
            }
            PadPhase::TwoPending | PadPhase::ThreePending => {
                if canceled {
                    self.phase = PadPhase::WaitAllUp;
                }
            }
            PadPhase::TwoScrolling => {
                if remaining < 2 {
                    self.phase = PadPhase::WaitAllUp;
                } else {
                    let (cx, cy) = centroid(points, Some(action_index));
                    self.two_last_cx = cx;
                    self.two_last_cy = cy;
                }
            }
            PadPhase::Idle | PadPhase::WaitAllUp => {}
        }
    }

    fn on_up(&mut self, ts: i64, canceled: bool, batch: &mut EvdevBatch) {
        if !canceled && !self.had_button_in_gesture {
            let elapsed = ts - self.down_time;
            let click_btn = match self.phase {
                PadPhase::OnePending if elapsed <= TAP_TIMEOUT_MS => Some(BTN_LEFT),
                PadPhase::TwoPending if elapsed <= TWO_FINGER_TAP_TIMEOUT_MS => Some(BTN_RIGHT),
                PadPhase::ThreePending if elapsed <= THREE_FINGER_TAP_TIMEOUT_MS => {
                    Some(BTN_MIDDLE)
                }
                _ => None,
            };
            if let Some(btn) = click_btn {
                batch.add(EV_KEY, btn, 1, ts).syn(ts);
                batch.add(EV_KEY, btn, 0, ts);
            }
        }
        self.reset_gesture();
    }

    fn find_primary(&self, points: &[TouchPoint]) -> Option<TouchPoint> {
        if let Some(id) = self.primary_id
            && let Some(&p) = points.iter().find(|p| p.id == id)
        {
            return Some(p);
        }
        points.first().copied()
    }

    fn reset_gesture(&mut self) {
        self.phase = PadPhase::Idle;
        self.primary_id = None;
        self.had_button_in_gesture = false;
        self.kinematics.reset_all();
        self.scroll_accum_x = 0.0;
        self.scroll_accum_y = 0.0;
    }
}
