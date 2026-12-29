//! Multi-finger (2-finger scroll/pinch-zoom, 260 ms companion scroll-to-pinch promotion, and
//! 3-finger normal/companion entry & exit) transitions for `PointerEngine`.

use crate::evdev::{EvdevBatch, WHEEL_HI_RES_STEP};
use crate::gesture::{MAX_VIEWPORT_ZOOM, Viewport, ZOOM_ACTIVE_EPS, ZOOM_SNAP_EPS, centroid};
use crate::pointer::{
    DEADZONE_MM, DRAG_THRESHOLD_MM, Phase, PointerEngine, TWO_FINGER_SCROLL_THRESHOLD_MM,
    emit_rel_delta,
};
use crate::types::{PacketSink, TouchPoint, UiEventSink};

const PINCH_THRESHOLD_MM: f32 = 2.4;
const ZOOM_RESUME_SLOP_MM: f32 = 1.6;
const SCROLL_MM_PER_NOTCH: f32 = 4.2;
const MIN_SPAN_PX: f32 = 16.0;

/// Window after entering 2-finger scroll during which a diverging pinch promotes to `TwoZooming`
/// in companion mode.
pub const SCROLL_PROMOTE_TO_PINCH_MS: i64 = 260;
const PINCH_PROMOTE_MM: f32 = 4.0;
const COMPANION_PINCH_HI_RES_PER_LN: f32 = 360.0;

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct TwoFingerTrack {
    pub down_time: i64,
    pub scroll_entered_ms: i64,
    pub scroll_start_cx: f32,
    pub scroll_start_cy: f32,
    pub scroll_start_span: f32,
    pub start_cx: f32,
    pub start_cy: f32,
    pub last_cx: f32,
    pub last_cy: f32,
    pub start_span: f32,
    pub last_span: f32,
    pub scroll_accum_x: f32,
    pub scroll_accum_y: f32,
    pub pinch_accum: f32,
}

impl TwoFingerTrack {
    pub(super) fn reset_accumulators(&mut self) {
        self.scroll_accum_x = 0.0;
        self.scroll_accum_y = 0.0;
        self.pinch_accum = 0.0;
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct CompanionThreeTrack {
    pub start_ms: i64,
    pub start_cx: f32,
    pub start_cy: f32,
    pub last_cx: f32,
    pub last_cy: f32,
    pub pointer_lifted: bool,
}

impl PointerEngine {
    pub(super) fn handle_secondary_down(
        &mut self,
        points: &[TouchPoint],
        ts: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        self.long_press.cancel(ui);
        if matches!(
            self.phase,
            Phase::OneDoubleDrag | Phase::LongPressed | Phase::WaitAllUp
        ) {
            return;
        }
        if points.len() >= 3 {
            if matches!(self.phase, Phase::OnePending | Phase::TwoPending) {
                if self.companion_mode {
                    let (cx, cy) = centroid(points, None);
                    self.phase = Phase::CompanionThreePending;
                    self.three = CompanionThreeTrack {
                        start_ms: ts,
                        start_cx: cx,
                        start_cy: cy,
                        last_cx: cx,
                        last_cy: cy,
                        pointer_lifted: false,
                    };
                } else {
                    self.phase = Phase::ThreePending;
                    self.three_finger.start(points, ts);
                }
            } else {
                self.three_finger.reset();
                self.phase = Phase::WaitAllUp;
            }
            return;
        }
        self.release_gesture_left_if_held(ts, packets);
        self.phase = Phase::TwoPending;
        let (cx, cy) = centroid(points, None);
        let span = pointer_span(points, None);
        self.two = TwoFingerTrack {
            down_time: ts,
            start_cx: cx,
            start_cy: cy,
            last_cx: cx,
            last_cy: cy,
            start_span: span,
            last_span: span,
            ..TwoFingerTrack::default()
        };
    }

    pub(super) fn handle_two_pending_move(
        &mut self,
        points: &[TouchPoint],
        ts: i64,
        viewport: &Viewport,
    ) {
        if points.len() < 2 {
            if let Some(p) = points.first()
                && viewport.dist_mm(p.x - self.two.start_cx, p.y - self.two.start_cy) > DEADZONE_MM
            {
                self.phase = Phase::WaitAllUp;
            }
            return;
        }
        let (cx, cy) = centroid(points, None);
        let span = pointer_span(points, None);
        let span_delta_mm = (span - self.two.start_span).abs() / viewport.px_per_mm();
        let centroid_delta_mm = viewport.dist_mm(cx - self.two.start_cx, cy - self.two.start_cy);

        if !self.companion_mode && viewport.zoom > ZOOM_ACTIVE_EPS {
            if span_delta_mm > ZOOM_RESUME_SLOP_MM
                || centroid_delta_mm > TWO_FINGER_SCROLL_THRESHOLD_MM
            {
                self.enter_two_zooming(cx, cy, span);
            }
            return;
        }

        if span_delta_mm > PINCH_THRESHOLD_MM && span_delta_mm > centroid_delta_mm * 0.65 {
            self.enter_two_zooming(cx, cy, span);
        } else if centroid_delta_mm > TWO_FINGER_SCROLL_THRESHOLD_MM {
            self.phase = Phase::TwoScrolling;
            self.two.scroll_entered_ms = ts;
            self.two.scroll_start_cx = cx;
            self.two.scroll_start_cy = cy;
            self.two.scroll_start_span = span.max(MIN_SPAN_PX);
            self.two.last_cx = cx;
            self.two.last_cy = cy;
            self.two.last_span = span.max(MIN_SPAN_PX);
        }
    }

    pub(super) fn handle_two_scroll(
        &mut self,
        points: &[TouchPoint],
        ts: i64,
        viewport: &Viewport,
    ) -> Option<(i32, i32)> {
        let (cx, cy) = centroid(points, None);
        let cur_span = pointer_span(points, None).max(MIN_SPAN_PX);

        if self.companion_mode && (ts - self.two.scroll_entered_ms) <= SCROLL_PROMOTE_TO_PINCH_MS {
            let span_change_mm =
                (cur_span - self.two.scroll_start_span).abs() / viewport.px_per_mm();
            let scroll_travel_mm =
                viewport.dist_mm(cx - self.two.scroll_start_cx, cy - self.two.scroll_start_cy);
            if span_change_mm >= PINCH_PROMOTE_MM && span_change_mm >= scroll_travel_mm * 0.65 {
                self.enter_two_zooming(cx, cy, cur_span);
                return None;
            }
        }

        let (dx_mm, dy_mm) = viewport.delta_mm(cx - self.two.last_cx, cy - self.two.last_cy);
        self.two.last_cx = cx;
        self.two.last_cy = cy;
        self.two.last_span = cur_span;

        let dir = if self.natural_scroll { 1.0 } else { -1.0 };
        self.two.scroll_accum_x += dx_mm * dir;
        self.two.scroll_accum_y += dy_mm * dir;
        let hi_res_per_mm = WHEEL_HI_RES_STEP as f32 / SCROLL_MM_PER_NOTCH;
        let step_v = (self.two.scroll_accum_y * hi_res_per_mm) as i32;
        let step_h = (-self.two.scroll_accum_x * hi_res_per_mm) as i32;
        if step_v != 0 {
            self.two.scroll_accum_y -= step_v as f32 / hi_res_per_mm;
        }
        if step_h != 0 {
            self.two.scroll_accum_x += step_h as f32 / hi_res_per_mm;
        }
        (step_v != 0 || step_h != 0).then_some((step_v, step_h))
    }

    pub(super) fn handle_two_zoom(
        &mut self,
        points: &[TouchPoint],
        viewport: &mut Viewport,
        ui: &mut dyn UiEventSink,
    ) -> Option<(i32, i32)> {
        let (cx, cy) = centroid(points, None);
        let cur_span = pointer_span(points, None).max(MIN_SPAN_PX);
        let prev_span = self.two.last_span.max(MIN_SPAN_PX);

        if self.companion_mode {
            self.two.last_cx = cx;
            self.two.last_cy = cy;
            self.two.last_span = cur_span;
            let ratio = (cur_span / prev_span).clamp(0.25, 4.0);
            self.two.pinch_accum += ratio.ln() * COMPANION_PINCH_HI_RES_PER_LN;
            let step_v = self.two.pinch_accum.trunc() as i32;
            if step_v != 0 {
                self.two.pinch_accum -= step_v as f32;
                return Some((step_v, 0));
            }
            return None;
        }

        let w = viewport.width.max(1) as f32;
        let h = viewport.height.max(1) as f32;
        let anchor_x = viewport.pan_x + (self.two.last_cx / w) / viewport.zoom;
        let anchor_y = viewport.effective_pan_y() + (self.two.last_cy / h) / viewport.zoom;
        let raw_zoom = (viewport.zoom * (cur_span / prev_span)).clamp(1.0, MAX_VIEWPORT_ZOOM);
        let next_zoom = if raw_zoom < ZOOM_SNAP_EPS {
            1.0
        } else {
            raw_zoom
        };
        let max_pan_x = (1.0 - 1.0 / next_zoom).max(0.0);
        let max_pan_y = viewport.max_pan_y_for(next_zoom);
        let next_pan_x = (anchor_x - (cx / w) / next_zoom).clamp(0.0, max_pan_x);
        let next_pan_y = (anchor_y - (cy / h) / next_zoom).clamp(0.0, max_pan_y);

        self.two.last_cx = cx;
        self.two.last_cy = cy;
        self.two.last_span = cur_span;
        viewport.update(next_zoom, next_pan_x, next_pan_y, ui);
        None
    }

    pub(super) fn handle_companion_three_pending_move(
        &mut self,
        points: &[TouchPoint],
        ts: i64,
        viewport: &Viewport,
        batch: &mut EvdevBatch,
    ) {
        if points.len() < 3 || self.three.pointer_lifted {
            return;
        }
        let (cx, cy) = centroid(points, None);
        if viewport.dist_mm(cx - self.three.start_cx, cy - self.three.start_cy) <= DRAG_THRESHOLD_MM
        {
            return;
        }
        if self.three_finger_middle_drag {
            self.phase = Phase::CompanionThreeDragging;
            self.three.last_cx = cx;
            self.three.last_cy = cy;
            self.kinematics.reset_all();
            self.kinematics.anchor_time(ts);
            self.press_gesture_middle(batch, ts);
        } else {
            self.phase = Phase::WaitAllUp;
        }
    }

    pub(super) fn handle_companion_three_drag_move(
        &mut self,
        points: &[TouchPoint],
        ts: i64,
        viewport: &Viewport,
        batch: &mut EvdevBatch,
    ) {
        if points.len() < 3 {
            return;
        }
        let (cx, cy) = centroid(points, None);
        let (dx_mm, dy_mm) = viewport.delta_mm(cx - self.three.last_cx, cy - self.three.last_cy);
        self.three.last_cx = cx;
        self.three.last_cy = cy;
        let (rx, ry) = self
            .kinematics
            .step_mm(dx_mm, dy_mm, ts, self.sensitivity, 1.0);
        emit_rel_delta(batch, rx, ry, ts);
    }

    pub(super) fn handle_secondary_up(
        &mut self,
        points: &[TouchPoint],
        action_index: usize,
        ts: i64,
        canceled: bool,
        packets: &mut dyn PacketSink,
    ) {
        let remaining = points.len().saturating_sub(1);
        match self.phase {
            Phase::OnePending | Phase::OneMoving | Phase::OneDoubleDrag => {
                if points.get(action_index).map(|p| p.id) == self.primary_pointer_id {
                    self.release_gesture_left_if_held(ts, packets);
                    self.phase = Phase::WaitAllUp;
                }
            }
            Phase::TwoPending => {
                if canceled {
                    self.phase = Phase::WaitAllUp;
                }
            }
            Phase::TwoScrolling | Phase::TwoZooming => {
                if remaining < 2 {
                    self.phase = Phase::WaitAllUp;
                } else {
                    let (cx, cy) = centroid(points, Some(action_index));
                    self.two.last_cx = cx;
                    self.two.last_cy = cy;
                    self.two.last_span = pointer_span(points, Some(action_index)).max(MIN_SPAN_PX);
                }
            }
            Phase::ThreePending => {
                if canceled {
                    self.three_finger.reset();
                    self.phase = Phase::WaitAllUp;
                } else {
                    self.three_finger.on_pointer_up(remaining);
                }
            }
            Phase::CompanionThreePending => {
                if canceled {
                    self.phase = Phase::WaitAllUp;
                } else if remaining < 3 {
                    self.three.pointer_lifted = true;
                }
            }
            Phase::CompanionThreeDragging => {
                if canceled || remaining < 3 {
                    self.release_gesture_middle_if_held(ts, packets);
                    self.phase = Phase::WaitAllUp;
                } else {
                    let (cx, cy) = centroid(points, Some(action_index));
                    self.three.last_cx = cx;
                    self.three.last_cy = cy;
                }
            }
            Phase::Idle | Phase::LongPressed | Phase::WaitAllUp => {}
        }
    }

    fn enter_two_zooming(&mut self, cx: f32, cy: f32, span: f32) {
        self.phase = Phase::TwoZooming;
        self.two.last_cx = cx;
        self.two.last_cy = cy;
        self.two.last_span = span.max(MIN_SPAN_PX);
        self.two.pinch_accum = 0.0;
    }
}

fn pointer_span(points: &[TouchPoint], exclude_index: Option<usize>) -> f32 {
    let mut remaining = points
        .iter()
        .enumerate()
        .filter(|&(i, _)| Some(i) != exclude_index)
        .map(|(_, p)| p);
    match (remaining.next(), remaining.next()) {
        (Some(a), Some(b)) => (b.x - a.x).hypot(b.y - a.y),
        _ => 0.0,
    }
}
