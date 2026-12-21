//! Multi-finger (2-finger scroll/pinch-zoom and 3-finger entry/exit) transitions for
//! `PointerEngine`.

use crate::evdev::WHEEL_HI_RES_STEP;
use crate::gesture::{MAX_VIEWPORT_ZOOM, Viewport, ZOOM_ACTIVE_EPS, ZOOM_SNAP_EPS, centroid};
use crate::pointer::{Phase, PointerEngine, TAP_SLOP_DP};
use crate::types::{PacketSink, TouchPoint, UiEventSink};

const SCROLL_SLOP_DP: f32 = 9.0;
const PINCH_SLOP_DP: f32 = 14.0;
const ZOOM_RESUME_SLOP_DP: f32 = 10.0;
const SCROLL_DP_PER_NOTCH: f32 = 26.0;
const MIN_SPAN_PX: f32 = 16.0;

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
                self.phase = Phase::ThreePending;
                self.three_finger.start(points, ts);
            } else {
                self.three_finger.reset();
                self.phase = Phase::WaitAllUp;
            }
            return;
        }
        self.release_gesture_left_if_held(ts, packets);
        self.phase = Phase::TwoPending;
        self.multi_down_time = ts;
        let (cx, cy) = centroid(points, None);
        let span = pointer_span(points, None);
        self.two_start_cx = cx;
        self.two_start_cy = cy;
        self.two_last_cx = cx;
        self.two_last_cy = cy;
        self.two_start_span = span;
        self.two_last_span = span;
        self.scroll_accum_x = 0.0;
        self.scroll_accum_y = 0.0;
    }

    pub(super) fn handle_two_pending_move(&mut self, points: &[TouchPoint], viewport: &Viewport) {
        let d = viewport.px_per_dp();
        if points.len() < 2 {
            if let Some(p) = points.first()
                && (p.x - self.two_start_cx).hypot(p.y - self.two_start_cy) > TAP_SLOP_DP * d
            {
                self.phase = Phase::WaitAllUp;
            }
            return;
        }
        let (cx, cy) = centroid(points, None);
        let span = pointer_span(points, None);
        let span_delta = (span - self.two_start_span).abs();
        let centroid_delta = (cx - self.two_start_cx).hypot(cy - self.two_start_cy);

        if viewport.zoom > ZOOM_ACTIVE_EPS {
            if span_delta > ZOOM_RESUME_SLOP_DP * d || centroid_delta > SCROLL_SLOP_DP * d {
                self.phase = Phase::TwoZooming;
                self.two_last_cx = cx;
                self.two_last_cy = cy;
                self.two_last_span = span.max(MIN_SPAN_PX);
            }
            return;
        }

        if span_delta > PINCH_SLOP_DP * d && span_delta > centroid_delta * 0.65 {
            self.phase = Phase::TwoZooming;
            self.two_last_cx = cx;
            self.two_last_cy = cy;
            self.two_last_span = span.max(MIN_SPAN_PX);
        } else if centroid_delta > SCROLL_SLOP_DP * d {
            self.phase = Phase::TwoScrolling;
            self.two_last_cx = cx;
            self.two_last_cy = cy;
        }
    }

    pub(super) fn handle_two_scroll(
        &mut self,
        points: &[TouchPoint],
        viewport: &Viewport,
    ) -> Option<(i32, i32)> {
        let (cx, cy) = centroid(points, None);
        let dx = cx - self.two_last_cx;
        let dy = cy - self.two_last_cy;
        self.two_last_cx = cx;
        self.two_last_cy = cy;

        let dir = if self.natural_scroll { 1.0 } else { -1.0 };
        self.scroll_accum_x += dx * dir;
        self.scroll_accum_y += dy * dir;
        let hi_res_per_px = WHEEL_HI_RES_STEP as f32 / (SCROLL_DP_PER_NOTCH * viewport.px_per_dp());
        let step_v = (self.scroll_accum_y * hi_res_per_px) as i32;
        let step_h = (-self.scroll_accum_x * hi_res_per_px) as i32;
        if step_v != 0 {
            self.scroll_accum_y -= step_v as f32 / hi_res_per_px;
        }
        if step_h != 0 {
            self.scroll_accum_x += step_h as f32 / hi_res_per_px;
        }
        if step_v != 0 || step_h != 0 {
            Some((step_v, step_h))
        } else {
            None
        }
    }

    pub(super) fn handle_two_zoom(
        &mut self,
        points: &[TouchPoint],
        viewport: &mut Viewport,
        ui: &mut dyn UiEventSink,
    ) {
        let (cx, cy) = centroid(points, None);
        let cur_span = pointer_span(points, None).max(MIN_SPAN_PX);
        let prev_span = self.two_last_span.max(MIN_SPAN_PX);
        let w = viewport.width.max(1) as f32;
        let h = viewport.height.max(1) as f32;

        let anchor_x = viewport.pan_x + (self.two_last_cx / w) / viewport.zoom;
        let anchor_y = viewport.effective_pan_y() + (self.two_last_cy / h) / viewport.zoom;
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

        self.two_last_cx = cx;
        self.two_last_cy = cy;
        self.two_last_span = cur_span;
        viewport.update(next_zoom, next_pan_x, next_pan_y, ui);
    }

    pub(super) fn handle_secondary_up(&mut self, points: &[TouchPoint], action_index: usize) {
        if self.phase == Phase::ThreePending {
            self.three_finger
                .on_pointer_up(points.len().saturating_sub(1));
            return;
        }
        if matches!(self.phase, Phase::TwoScrolling | Phase::TwoZooming) {
            if points.len().saturating_sub(1) < 2 {
                self.phase = Phase::WaitAllUp;
            } else {
                let (cx, cy) = centroid(points, Some(action_index));
                self.two_last_cx = cx;
                self.two_last_cy = cy;
                self.two_last_span = pointer_span(points, Some(action_index)).max(MIN_SPAN_PX);
            }
        }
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
