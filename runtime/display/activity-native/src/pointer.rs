//! Relative trackpad (`TouchMode::Touchpad`) and touch-as-mouse (`TouchMode::TouchPointer`)
//! gesture recognizer ported from `DisplayPointerGestureRecognizer`, with deadline-based
//! long-press timing, one-shot right-click, and 3-finger tap/swipe shortcuts.

use crate::evdev::{
    ABS_X, ABS_Y, BTN_LEFT, BTN_RIGHT, DEV_ABS_MOUSE, DEV_REL_MOUSE, EV_ABS, EV_KEY, EV_REL,
    EvdevBatch, REL_X, REL_Y, WHEEL_HI_RES_STEP,
};
use crate::multitouch::{
    MAX_VIEWPORT_ZOOM, THREE_FINGER_SLOP_DP, THREE_FINGER_TAP_TIMEOUT_MS, ThreeFingerSwipe,
    Viewport, ZOOM_ACTIVE_EPS, ZOOM_SNAP_EPS, centroid, classify_three_finger_swipe,
};
use crate::types::{
    ActivityUiEvent, GestureFeedback, MOTION_ACTION_CANCEL, MOTION_ACTION_DOWN, MOTION_ACTION_MOVE,
    MOTION_ACTION_POINTER_DOWN, MOTION_ACTION_POINTER_UP, MOTION_ACTION_UP, MotionSample,
    PacketSink, TouchMode, TouchPoint, TouchVisual, UiEventSink,
};

const TAP_TIMEOUT_MS: i64 = 260;
const TWO_FINGER_TAP_TIMEOUT_MS: i64 = 280;
const DOUBLE_TAP_WINDOW_MS: i64 = 300;
const LONG_PRESS_MS: i64 = 420;

const TAP_SLOP_DP: f32 = 10.0;
const DOUBLE_TAP_SLOP_DP: f32 = 32.0;
const SCROLL_SLOP_DP: f32 = 9.0;
const PINCH_SLOP_DP: f32 = 14.0;
const ZOOM_RESUME_SLOP_DP: f32 = 10.0;
const SCROLL_DP_PER_NOTCH: f32 = 26.0;
const BASE_POINTER_GAIN: f32 = 1.6;
const MIN_SPAN_PX: f32 = 16.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Idle,
    OnePending,
    OneMoving,
    OneDoubleDrag,
    LongPressed,
    TwoPending,
    TwoScrolling,
    TwoZooming,
    ThreePending,
    WaitAllUp,
}

#[derive(Clone, Copy, Debug)]
struct PendingLongPress {
    deadline_ms: i64,
    mode: TouchMode,
    x: f32,
    y: f32,
}

/// Action returned from `PointerEngine::process` for `InputEngine` to dispatch on wheel/keyboard.
#[derive(Clone, Copy, Debug, Default)]
pub struct PointerOutcome {
    pub scroll_delta: Option<(i32, i32)>,
    pub three_finger_swipe: Option<ThreeFingerSwipe>,
}

pub struct PointerEngine {
    pub sensitivity: f32,
    pub natural_scroll: bool,
    pub virtual_drag_locked: bool,

    phase: Phase,
    pending_long_press: Option<PendingLongPress>,
    gesture_left_down: bool,
    gesture_left_device: u8,

    down_time: i64,
    start_x: f32,
    start_y: f32,
    last_x: f32,
    last_y: f32,
    last_move_time: i64,
    rel_rem_x: f32,
    rel_rem_y: f32,

    last_left_tap_time: i64,
    last_left_tap_x: f32,
    last_left_tap_y: f32,

    multi_down_time: i64,
    two_start_cx: f32,
    two_start_cy: f32,
    two_last_cx: f32,
    two_last_cy: f32,
    two_start_span: f32,
    two_last_span: f32,
    three_moved_past_tap: bool,
    scroll_accum_x: f32,
    scroll_accum_y: f32,
}

impl Default for PointerEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl PointerEngine {
    pub fn new() -> Self {
        Self {
            sensitivity: 1.0,
            natural_scroll: true,
            virtual_drag_locked: false,
            phase: Phase::Idle,
            pending_long_press: None,
            gesture_left_down: false,
            gesture_left_device: DEV_REL_MOUSE,
            down_time: 0,
            start_x: 0.0,
            start_y: 0.0,
            last_x: 0.0,
            last_y: 0.0,
            last_move_time: 0,
            rel_rem_x: 0.0,
            rel_rem_y: 0.0,
            last_left_tap_time: 0,
            last_left_tap_x: 0.0,
            last_left_tap_y: 0.0,
            multi_down_time: 0,
            two_start_cx: 0.0,
            two_start_cy: 0.0,
            two_last_cx: 0.0,
            two_last_cy: 0.0,
            two_start_span: 0.0,
            two_last_span: 0.0,
            three_moved_past_tap: false,
            scroll_accum_x: 0.0,
            scroll_accum_y: 0.0,
        }
    }

    pub fn next_deadline_ms(&self) -> Option<i64> {
        self.pending_long_press.map(|lp| lp.deadline_ms)
    }

    pub fn on_timer(
        &mut self,
        now_ms: i64,
        viewport: &Viewport,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        let Some(lp) = self.pending_long_press else {
            return;
        };
        if now_ms < lp.deadline_ms {
            return;
        }
        self.pending_long_press = None;
        if self.phase != Phase::OnePending {
            return;
        }
        self.phase = Phase::LongPressed;
        let mut batch = EvdevBatch::new(pointer_device_for(lp.mode), 8);
        if lp.mode == TouchMode::TouchPointer {
            emit_absolute_move(&mut batch, viewport, lp.x, lp.y, now_ms);
        }
        emit_click(&mut batch, BTN_RIGHT, now_ms);
        batch.flush(packets);
        ui.emit_ui(ActivityUiEvent::TouchVisual {
            kind: TouchVisual::RightClick,
            x: lp.x,
            y: lp.y,
        });
        ui.emit_ui(ActivityUiEvent::GestureFeedback {
            feedback: GestureFeedback::RightClick,
        });
    }

    pub fn process(
        &mut self,
        mode: TouchMode,
        sample: MotionSample<'_>,
        viewport: &mut Viewport,
        one_shot_right_click: &mut bool,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) -> PointerOutcome {
        let mut outcome = PointerOutcome::default();
        let mut batch = EvdevBatch::new(pointer_device_for(mode), 10);
        match sample.action {
            MOTION_ACTION_DOWN => {
                if let Some(&p) = sample.points.first() {
                    self.handle_primary_down(
                        mode,
                        p,
                        sample.time_ms,
                        viewport,
                        one_shot_right_click,
                        &mut batch,
                        ui,
                    );
                }
            }
            MOTION_ACTION_POINTER_DOWN => {
                self.handle_secondary_down(sample.points, sample.time_ms, packets, ui);
            }
            MOTION_ACTION_MOVE => {
                outcome = self.handle_move(
                    mode,
                    sample.points,
                    sample.time_ms,
                    viewport,
                    &mut batch,
                    ui,
                );
            }
            MOTION_ACTION_POINTER_UP => {
                self.handle_secondary_up(sample.points, sample.action_index);
            }
            MOTION_ACTION_UP => {
                if let Some(&p) = sample.points.first() {
                    self.handle_primary_up(
                        mode,
                        p,
                        sample.time_ms,
                        viewport,
                        &mut batch,
                        packets,
                        ui,
                    );
                } else {
                    self.cancel_long_press(ui);
                    self.release_gesture_left_if_held(sample.time_ms, packets);
                    self.reset_state();
                }
            }
            MOTION_ACTION_CANCEL => {
                self.cancel_long_press(ui);
                self.release_gesture_left_if_held(sample.time_ms, packets);
                self.reset_state();
            }
            _ => {}
        }
        batch.flush(packets);
        outcome
    }

    pub fn release_active(
        &mut self,
        ts: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        self.cancel_long_press(ui);
        self.release_gesture_left_if_held(ts, packets);
        self.reset_state();
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Primary touch-down needs mode, viewport, one-shot flag, and sinks"
    )]
    fn handle_primary_down(
        &mut self,
        mode: TouchMode,
        p: TouchPoint,
        ts: i64,
        viewport: &Viewport,
        one_shot_right_click: &mut bool,
        batch: &mut EvdevBatch,
        ui: &mut dyn UiEventSink,
    ) {
        self.cancel_long_press(ui);
        self.down_time = ts;
        self.start_x = p.x;
        self.start_y = p.y;
        self.last_x = p.x;
        self.last_y = p.y;
        self.last_move_time = ts;
        self.rel_rem_x = 0.0;
        self.rel_rem_y = 0.0;
        self.scroll_accum_x = 0.0;
        self.scroll_accum_y = 0.0;

        if *one_shot_right_click {
            *one_shot_right_click = false;
            self.phase = Phase::WaitAllUp;
            if mode == TouchMode::TouchPointer {
                emit_absolute_move(batch, viewport, p.x, p.y, ts);
            }
            emit_click(batch, BTN_RIGHT, ts);
            ui.emit_ui(ActivityUiEvent::TouchVisual {
                kind: TouchVisual::RightClick,
                x: p.x,
                y: p.y,
            });
            ui.emit_ui(ActivityUiEvent::GestureFeedback {
                feedback: GestureFeedback::RightClick,
            });
            ui.emit_ui(ActivityUiEvent::OneShotRightClickChanged { armed: false });
            return;
        }

        let within_double_tap = mode == TouchMode::Touchpad
            && !self.virtual_drag_locked
            && (ts - self.last_left_tap_time) <= DOUBLE_TAP_WINDOW_MS
            && (p.x - self.last_left_tap_x).hypot(p.y - self.last_left_tap_y)
                <= DOUBLE_TAP_SLOP_DP * viewport.px_per_dp();
        if within_double_tap {
            self.phase = Phase::OneDoubleDrag;
            self.press_gesture_left(batch, ts);
            return;
        }

        self.phase = Phase::OnePending;
        if !self.virtual_drag_locked {
            self.pending_long_press = Some(PendingLongPress {
                deadline_ms: ts + LONG_PRESS_MS,
                mode,
                x: p.x,
                y: p.y,
            });
            ui.emit_ui(ActivityUiEvent::TouchVisual {
                kind: TouchVisual::LongPressStart,
                x: p.x,
                y: p.y,
            });
        }
    }

    fn handle_secondary_down(
        &mut self,
        points: &[TouchPoint],
        ts: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        self.cancel_long_press(ui);
        if matches!(self.phase, Phase::OneDoubleDrag | Phase::LongPressed) {
            return;
        }
        if points.len() >= 3 {
            if matches!(self.phase, Phase::OnePending | Phase::TwoPending) {
                self.phase = Phase::ThreePending;
                self.multi_down_time = ts;
                let (cx, cy) = centroid(points, None);
                self.two_start_cx = cx;
                self.two_start_cy = cy;
                self.three_moved_past_tap = false;
            } else {
                self.phase = Phase::WaitAllUp;
            }
            return;
        }
        self.release_gesture_left_if_held(ts, packets);
        self.phase = Phase::TwoPending;
        self.multi_down_time = ts;
        let (cx, cy) = centroid(points, None);
        let span = pointer_span(points);
        self.two_start_cx = cx;
        self.two_start_cy = cy;
        self.two_last_cx = cx;
        self.two_last_cy = cy;
        self.two_start_span = span;
        self.two_last_span = span;
        self.scroll_accum_x = 0.0;
        self.scroll_accum_y = 0.0;
    }

    fn handle_move(
        &mut self,
        mode: TouchMode,
        points: &[TouchPoint],
        ts: i64,
        viewport: &mut Viewport,
        batch: &mut EvdevBatch,
        ui: &mut dyn UiEventSink,
    ) -> PointerOutcome {
        let mut outcome = PointerOutcome::default();
        match self.phase {
            Phase::OnePending => {
                if let Some(&p) = points.first() {
                    self.handle_one_pending_move(mode, p, ts, viewport, batch, ui);
                }
            }
            Phase::OneMoving | Phase::OneDoubleDrag => {
                if let Some(&p) = points.first() {
                    self.handle_one_active_move(mode, p, ts, viewport, batch);
                }
            }
            Phase::TwoPending => self.handle_two_pending_move(points, viewport),
            Phase::TwoScrolling if points.len() >= 2 => {
                outcome.scroll_delta = self.handle_two_scroll(points, viewport);
            }
            Phase::TwoZooming if points.len() >= 2 => {
                self.handle_two_zoom(points, viewport, ui);
            }
            Phase::ThreePending => {
                let (cx, cy) = centroid(points, None);
                let dx = cx - self.two_start_cx;
                let dy = cy - self.two_start_cy;
                let d = viewport.px_per_dp();
                if dx.hypot(dy) > THREE_FINGER_SLOP_DP * d {
                    self.three_moved_past_tap = true;
                }
                if let Some(swipe) = classify_three_finger_swipe(dx, dy, d) {
                    self.phase = Phase::WaitAllUp;
                    outcome.three_finger_swipe = Some(swipe);
                }
            }
            Phase::Idle
            | Phase::LongPressed
            | Phase::WaitAllUp
            | Phase::TwoScrolling
            | Phase::TwoZooming => {}
        }
        outcome
    }

    fn handle_one_pending_move(
        &mut self,
        mode: TouchMode,
        p: TouchPoint,
        ts: i64,
        viewport: &Viewport,
        batch: &mut EvdevBatch,
        ui: &mut dyn UiEventSink,
    ) {
        if (p.x - self.start_x).hypot(p.y - self.start_y) <= TAP_SLOP_DP * viewport.px_per_dp() {
            return;
        }
        self.cancel_long_press(ui);
        self.phase = Phase::OneMoving;
        self.last_x = p.x;
        self.last_y = p.y;
        self.last_move_time = ts;
        if mode == TouchMode::TouchPointer {
            emit_absolute_move(batch, viewport, self.start_x, self.start_y, ts);
            if !self.virtual_drag_locked {
                self.press_gesture_left(batch, ts);
            }
            emit_absolute_move(batch, viewport, p.x, p.y, ts);
        }
    }

    fn handle_one_active_move(
        &mut self,
        mode: TouchMode,
        p: TouchPoint,
        ts: i64,
        viewport: &Viewport,
        batch: &mut EvdevBatch,
    ) {
        if mode == TouchMode::TouchPointer {
            emit_absolute_move(batch, viewport, p.x, p.y, ts);
            self.last_x = p.x;
            self.last_y = p.y;
            self.last_move_time = ts;
            return;
        }
        let dx = p.x - self.last_x;
        let dy = p.y - self.last_y;
        let dt_ms = (ts - self.last_move_time).clamp(4, 50) as f32;
        self.last_x = p.x;
        self.last_y = p.y;
        self.last_move_time = ts;

        let d = viewport.px_per_dp();
        let speed_dp_per_sec = (dx.hypot(dy) / d) * (1000.0 / dt_ms);
        let gain = BASE_POINTER_GAIN * self.sensitivity * pointer_acceleration(speed_dp_per_sec)
            / viewport.zoom.sqrt();
        self.rel_rem_x += (dx / d) * gain;
        self.rel_rem_y += (dy / d) * gain;
        let rx = self.rel_rem_x as i32;
        let ry = self.rel_rem_y as i32;
        self.rel_rem_x -= rx as f32;
        self.rel_rem_y -= ry as f32;
        if rx != 0 {
            batch.add(EV_REL, REL_X, rx, ts);
        }
        if ry != 0 {
            batch.add(EV_REL, REL_Y, ry, ts);
        }
        if !batch.is_empty() {
            batch.syn(ts);
        }
    }

    fn handle_two_pending_move(&mut self, points: &[TouchPoint], viewport: &Viewport) {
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
        let span = pointer_span(points);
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

    fn handle_two_scroll(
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

    fn handle_two_zoom(
        &mut self,
        points: &[TouchPoint],
        viewport: &mut Viewport,
        ui: &mut dyn UiEventSink,
    ) {
        let (cx, cy) = centroid(points, None);
        let cur_span = pointer_span(points).max(MIN_SPAN_PX);
        let prev_span = self.two_last_span.max(MIN_SPAN_PX);
        let w = viewport.width.max(1) as f32;
        let h = viewport.height.max(1) as f32;

        let anchor_x = viewport.pan_x + (self.two_last_cx / w) / viewport.zoom;
        let anchor_y = viewport.pan_y + (self.two_last_cy / h) / viewport.zoom;
        let raw_zoom = (viewport.zoom * (cur_span / prev_span)).clamp(1.0, MAX_VIEWPORT_ZOOM);
        let next_zoom = if raw_zoom < ZOOM_SNAP_EPS {
            1.0
        } else {
            raw_zoom
        };
        let max_pan = (1.0 - 1.0 / next_zoom).max(0.0);
        let next_pan_x = (anchor_x - (cx / w) / next_zoom).clamp(0.0, max_pan);
        let next_pan_y = (anchor_y - (cy / h) / next_zoom).clamp(0.0, max_pan);

        self.two_last_cx = cx;
        self.two_last_cy = cy;
        self.two_last_span = cur_span;
        viewport.update(next_zoom, next_pan_x, next_pan_y, ui);
    }

    fn handle_secondary_up(&mut self, points: &[TouchPoint], action_index: usize) {
        if matches!(self.phase, Phase::TwoScrolling | Phase::TwoZooming) {
            if points.len().saturating_sub(1) < 2 {
                self.phase = Phase::WaitAllUp;
            } else {
                let (cx, cy) = centroid(points, Some(action_index));
                self.two_last_cx = cx;
                self.two_last_cy = cy;
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Primary touch-up finalizes taps and releases held gesture buttons"
    )]
    fn handle_primary_up(
        &mut self,
        mode: TouchMode,
        p: TouchPoint,
        ts: i64,
        viewport: &Viewport,
        batch: &mut EvdevBatch,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        self.cancel_long_press(ui);
        match self.phase {
            Phase::OnePending => {
                if (ts - self.down_time) <= TAP_TIMEOUT_MS && !self.virtual_drag_locked {
                    if mode == TouchMode::TouchPointer {
                        emit_absolute_move(batch, viewport, p.x, p.y, ts);
                    }
                    emit_click(batch, BTN_LEFT, ts);
                    ui.emit_ui(ActivityUiEvent::TouchVisual {
                        kind: TouchVisual::Tap,
                        x: p.x,
                        y: p.y,
                    });
                    self.last_left_tap_time = ts;
                    self.last_left_tap_x = p.x;
                    self.last_left_tap_y = p.y;
                }
            }
            Phase::OneDoubleDrag => {
                self.release_gesture_left_if_held(ts, packets);
                self.last_left_tap_time = 0;
            }
            Phase::OneMoving => self.release_gesture_left_if_held(ts, packets),
            Phase::TwoPending => {
                if (ts - self.multi_down_time) <= TWO_FINGER_TAP_TIMEOUT_MS {
                    if mode == TouchMode::TouchPointer {
                        emit_absolute_move(
                            batch,
                            viewport,
                            self.two_start_cx,
                            self.two_start_cy,
                            ts,
                        );
                    }
                    emit_click(batch, BTN_RIGHT, ts);
                    ui.emit_ui(ActivityUiEvent::TouchVisual {
                        kind: TouchVisual::RightClick,
                        x: self.two_start_cx,
                        y: self.two_start_cy,
                    });
                    ui.emit_ui(ActivityUiEvent::GestureFeedback {
                        feedback: GestureFeedback::RightClick,
                    });
                }
            }
            Phase::ThreePending => {
                if !self.three_moved_past_tap
                    && (ts - self.multi_down_time) <= THREE_FINGER_TAP_TIMEOUT_MS
                {
                    ui.emit_ui(ActivityUiEvent::ThreeFingerTap);
                }
            }
            Phase::Idle
            | Phase::LongPressed
            | Phase::TwoScrolling
            | Phase::TwoZooming
            | Phase::WaitAllUp => {}
        }
        self.reset_state();
    }

    fn press_gesture_left(&mut self, batch: &mut EvdevBatch, ts: i64) {
        if !self.gesture_left_down {
            self.gesture_left_down = true;
            self.gesture_left_device = batch.device_idx();
            batch.add(EV_KEY, BTN_LEFT, 1, ts).syn(ts);
        }
    }

    fn release_gesture_left_if_held(&mut self, ts: i64, packets: &mut dyn PacketSink) {
        if self.gesture_left_down {
            self.gesture_left_down = false;
            let mut rel = EvdevBatch::new(self.gesture_left_device, 2);
            rel.add(EV_KEY, BTN_LEFT, 0, ts).syn(ts);
            rel.flush(packets);
        }
    }

    fn cancel_long_press(&mut self, ui: &mut dyn UiEventSink) {
        if let Some(lp) = self.pending_long_press.take() {
            ui.emit_ui(ActivityUiEvent::TouchVisual {
                kind: TouchVisual::LongPressCancel,
                x: lp.x,
                y: lp.y,
            });
        }
    }

    fn reset_state(&mut self) {
        self.phase = Phase::Idle;
        self.rel_rem_x = 0.0;
        self.rel_rem_y = 0.0;
        self.scroll_accum_x = 0.0;
        self.scroll_accum_y = 0.0;
        self.three_moved_past_tap = false;
    }
}

fn pointer_device_for(mode: TouchMode) -> u8 {
    match mode {
        TouchMode::TouchPointer => DEV_ABS_MOUSE,
        TouchMode::Touchpad | TouchMode::Multitouch => DEV_REL_MOUSE,
    }
}

fn emit_absolute_move(batch: &mut EvdevBatch, viewport: &Viewport, x: f32, y: f32, ts: i64) {
    batch.add(EV_ABS, ABS_X, viewport.norm_x(x), ts);
    batch.add(EV_ABS, ABS_Y, viewport.norm_y(y), ts);
    batch.syn(ts);
}

fn emit_click(batch: &mut EvdevBatch, button: u16, ts: i64) {
    batch.add(EV_KEY, button, 1, ts).syn(ts);
    batch.add(EV_KEY, button, 0, ts).syn(ts);
}

fn pointer_span(points: &[TouchPoint]) -> f32 {
    if points.len() >= 2 {
        (points[1].x - points[0].x).hypot(points[1].y - points[0].y)
    } else {
        0.0
    }
}

fn pointer_acceleration(speed_dp_per_sec: f32) -> f32 {
    if speed_dp_per_sec <= 120.0 {
        0.70
    } else if speed_dp_per_sec <= 500.0 {
        0.70 + ((speed_dp_per_sec - 120.0) / 380.0) * 0.65
    } else if speed_dp_per_sec <= 1600.0 {
        1.35 + ((speed_dp_per_sec - 500.0) / 1100.0) * 1.25
    } else {
        2.60
    }
}
