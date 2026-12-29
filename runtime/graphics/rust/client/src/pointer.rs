//! Relative trackpad (`TouchMode::Touchpad`) and touch-as-mouse (`TouchMode::TouchPointer`)
//! gesture recognizer with physical-millimeter calibration, EMA velocity smoothing, two-knee
//! Hermite acceleration, companion OLED touchpad behavior, and per-pointer cancel handling.

pub mod curve;
pub(crate) mod multi_finger;

use crate::evdev::{
    ABS_X, ABS_Y, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, DEV_ABS_MOUSE, DEV_REL_MOUSE, EV_ABS, EV_KEY,
    EV_REL, EvdevBatch, REL_X, REL_Y,
};
use crate::gesture::{
    LongPressTimer, THREE_FINGER_TAP_TIMEOUT_MS, ThreeFingerSwipe, ThreeFingerTracker, Viewport,
    emit_right_click_ui,
};
use crate::pointer::curve::CursorKinematics;
use crate::pointer::multi_finger::{CompanionThreeTrack, TwoFingerTrack};
use crate::types::{
    DisplayInputEvent, MOTION_ACTION_CANCEL, MOTION_ACTION_DOWN, MOTION_ACTION_MOVE,
    MOTION_ACTION_POINTER_DOWN, MOTION_ACTION_POINTER_UP, MOTION_ACTION_UP, MotionSample,
    PacketSink, TouchMode, TouchPoint, TouchVisual, UiEventSink,
};

const TAP_TIMEOUT_MS: i64 = 260;
const TWO_FINGER_TAP_TIMEOUT_MS: i64 = 280;
const DOUBLE_TAP_WINDOW_MS: i64 = 300;
const LONG_PRESS_MS: i64 = 420;

/// Physical-millimeter thresholds calibrated from sanitized `(xdpi, ydpi)`.
pub const DEADZONE_MM: f32 = 1.6;
pub const DRAG_THRESHOLD_MM: f32 = 1.2;
pub const TWO_FINGER_SCROLL_THRESHOLD_MM: f32 = 2.2;
const DOUBLE_TAP_SLOP_MM: f32 = 5.0;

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
    CompanionThreePending,
    CompanionThreeDragging,
    WaitAllUp,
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
    pub three_finger_middle_drag: bool,
    pub virtual_drag_locked: bool,

    companion_mode: bool,
    phase: Phase,
    long_press: LongPressTimer<TouchMode>,
    three_finger: ThreeFingerTracker,
    kinematics: CursorKinematics,

    gesture_left_down: bool,
    gesture_left_device: u8,
    gesture_middle_down: bool,
    primary_pointer_id: Option<i32>,
    double_drag_moved: bool,

    down_time: i64,
    start_x: f32,
    start_y: f32,
    last_x: f32,
    last_y: f32,
    last_left_tap_time: i64,
    last_left_tap_x: f32,
    last_left_tap_y: f32,

    two: TwoFingerTrack,
    three: CompanionThreeTrack,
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
            three_finger_middle_drag: false,
            virtual_drag_locked: false,
            companion_mode: false,
            phase: Phase::Idle,
            long_press: LongPressTimer::new(),
            three_finger: ThreeFingerTracker::new(),
            kinematics: CursorKinematics::new(),
            gesture_left_down: false,
            gesture_left_device: DEV_REL_MOUSE,
            gesture_middle_down: false,
            primary_pointer_id: None,
            double_drag_moved: false,
            down_time: 0,
            start_x: 0.0,
            start_y: 0.0,
            last_x: 0.0,
            last_y: 0.0,
            last_left_tap_time: 0,
            last_left_tap_x: 0.0,
            last_left_tap_y: 0.0,
            two: TwoFingerTrack::default(),
            three: CompanionThreeTrack::default(),
        }
    }

    pub fn set_companion_mode(&mut self, enabled: bool, ui: &mut dyn UiEventSink) {
        self.companion_mode = enabled;
        if enabled {
            self.long_press.cancel(ui);
        }
    }

    pub fn is_companion_zooming(&self) -> bool {
        self.companion_mode && self.phase == Phase::TwoZooming
    }

    pub fn next_deadline_ms(&self) -> Option<i64> {
        self.long_press.next_deadline_ms()
    }

    pub fn on_timer(
        &mut self,
        now_ms: i64,
        viewport: &Viewport,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        let Some(lp) = self.long_press.take_if_expired(now_ms) else {
            return;
        };
        if self.companion_mode || self.phase != Phase::OnePending {
            return;
        }
        self.phase = Phase::LongPressed;
        let mut batch = EvdevBatch::new(pointer_device_for(lp.payload), 8);
        if lp.payload == TouchMode::TouchPointer {
            emit_absolute_move(&mut batch, viewport, lp.x, lp.y, now_ms);
        }
        emit_click(&mut batch, BTN_RIGHT, now_ms);
        batch.flush(packets);
        emit_right_click_ui(lp.x, lp.y, ui);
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
                self.handle_secondary_up(
                    sample.points,
                    sample.action_index,
                    sample.time_ms,
                    sample.canceled,
                    packets,
                );
            }
            MOTION_ACTION_UP => {
                if sample.canceled {
                    self.release_active(sample.time_ms, packets, ui);
                } else if let Some(&p) = sample.points.first() {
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
                    self.release_active(sample.time_ms, packets, ui);
                }
            }
            MOTION_ACTION_CANCEL => {
                self.release_active(sample.time_ms, packets, ui);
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
        self.long_press.cancel(ui);
        self.release_gesture_left_if_held(ts, packets);
        self.release_gesture_middle_if_held(ts, packets);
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
        self.long_press.cancel(ui);
        self.three_finger.reset();
        self.primary_pointer_id = Some(p.id);
        self.double_drag_moved = false;
        self.down_time = ts;
        self.start_x = p.x;
        self.start_y = p.y;
        self.last_x = p.x;
        self.last_y = p.y;
        self.kinematics.reset_all();
        self.kinematics.anchor_time(ts);
        self.two.reset_accumulators();

        if *one_shot_right_click {
            *one_shot_right_click = false;
            self.phase = Phase::WaitAllUp;
            if mode == TouchMode::TouchPointer {
                emit_absolute_move(batch, viewport, p.x, p.y, ts);
            }
            emit_click(batch, BTN_RIGHT, ts);
            emit_right_click_ui(p.x, p.y, ui);
            ui.emit_ui(DisplayInputEvent::OneShotRightClickChanged { armed: false });
            return;
        }

        let within_double_tap = mode == TouchMode::Touchpad
            && !self.virtual_drag_locked
            && (ts - self.last_left_tap_time) <= DOUBLE_TAP_WINDOW_MS
            && viewport.dist_mm(p.x - self.last_left_tap_x, p.y - self.last_left_tap_y)
                <= DOUBLE_TAP_SLOP_MM;
        if within_double_tap {
            self.phase = Phase::OneDoubleDrag;
            self.press_gesture_left(batch, ts);
            return;
        }

        self.phase = Phase::OnePending;
        if !self.virtual_drag_locked && !self.companion_mode {
            self.long_press.arm(ts + LONG_PRESS_MS, p.x, p.y, mode, ui);
        }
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
                if let Some(p) = self.find_primary_point(points) {
                    self.handle_one_pending_move(mode, p, ts, viewport, batch, ui);
                }
            }
            Phase::OneMoving | Phase::OneDoubleDrag => {
                if let Some(p) = self.find_primary_point(points) {
                    self.handle_one_active_move(mode, p, ts, viewport, batch);
                }
            }
            Phase::TwoPending => self.handle_two_pending_move(points, ts, viewport),
            Phase::TwoScrolling if points.len() >= 2 => {
                outcome.scroll_delta = self.handle_two_scroll(points, ts, viewport);
            }
            Phase::TwoZooming if points.len() >= 2 => {
                outcome.scroll_delta = self.handle_two_zoom(points, viewport, ui);
            }
            Phase::ThreePending => {
                if let Some(swipe) = self.three_finger.on_move(points, viewport) {
                    self.phase = Phase::WaitAllUp;
                    outcome.three_finger_swipe = Some(swipe);
                }
            }
            Phase::CompanionThreePending => {
                self.handle_companion_three_pending_move(points, ts, viewport, batch);
            }
            Phase::CompanionThreeDragging => {
                self.handle_companion_three_drag_move(points, ts, viewport, batch);
            }
            Phase::Idle
            | Phase::LongPressed
            | Phase::WaitAllUp
            | Phase::TwoScrolling
            | Phase::TwoZooming => {}
        }
        outcome
    }

    fn find_primary_point(&self, points: &[TouchPoint]) -> Option<TouchPoint> {
        if let Some(id) = self.primary_pointer_id
            && let Some(&p) = points.iter().find(|p| p.id == id)
        {
            return Some(p);
        }
        points.first().copied()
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
        let threshold_mm = if self.virtual_drag_locked {
            DRAG_THRESHOLD_MM
        } else {
            DEADZONE_MM
        };
        if viewport.dist_mm(p.x - self.start_x, p.y - self.start_y) <= threshold_mm {
            return;
        }
        self.long_press.cancel(ui);
        self.phase = Phase::OneMoving;
        self.last_x = p.x;
        self.last_y = p.y;
        self.kinematics.anchor_time(ts);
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
            return;
        }
        if self.phase == Phase::OneDoubleDrag && !self.double_drag_moved {
            if viewport.dist_mm(p.x - self.start_x, p.y - self.start_y) <= DRAG_THRESHOLD_MM {
                return;
            }
            self.double_drag_moved = true;
            self.last_x = p.x;
            self.last_y = p.y;
            self.kinematics.anchor_time(ts);
            return;
        }
        let (dx_mm, dy_mm) = viewport.delta_mm(p.x - self.last_x, p.y - self.last_y);
        self.last_x = p.x;
        self.last_y = p.y;
        let zoom = if self.companion_mode {
            1.0
        } else {
            viewport.zoom
        };
        let (rx, ry) = self
            .kinematics
            .step_mm(dx_mm, dy_mm, ts, self.sensitivity, zoom);
        emit_rel_delta(batch, rx, ry, ts);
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
        self.long_press.cancel(ui);
        match self.phase {
            Phase::OnePending => {
                if (ts - self.down_time) <= TAP_TIMEOUT_MS && !self.virtual_drag_locked {
                    if mode == TouchMode::TouchPointer {
                        emit_absolute_move(batch, viewport, p.x, p.y, ts);
                    }
                    emit_click(batch, BTN_LEFT, ts);
                    ui.emit_ui(DisplayInputEvent::TouchVisual {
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
                if (ts - self.two.down_time) <= TWO_FINGER_TAP_TIMEOUT_MS {
                    if mode == TouchMode::TouchPointer {
                        emit_absolute_move(
                            batch,
                            viewport,
                            self.two.start_cx,
                            self.two.start_cy,
                            ts,
                        );
                    }
                    emit_click(batch, BTN_RIGHT, ts);
                    emit_right_click_ui(self.two.start_cx, self.two.start_cy, ui);
                }
            }
            Phase::ThreePending => self.three_finger.finish_up(ts, ui),
            Phase::CompanionThreePending => {
                if (ts - self.three.start_ms) <= THREE_FINGER_TAP_TIMEOUT_MS {
                    emit_click(batch, BTN_MIDDLE, ts);
                }
            }
            Phase::CompanionThreeDragging => self.release_gesture_middle_if_held(ts, packets),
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

    fn press_gesture_middle(&mut self, batch: &mut EvdevBatch, ts: i64) {
        if !self.gesture_middle_down {
            self.gesture_middle_down = true;
            batch.add(EV_KEY, BTN_MIDDLE, 1, ts).syn(ts);
        }
    }

    fn release_gesture_middle_if_held(&mut self, ts: i64, packets: &mut dyn PacketSink) {
        if self.gesture_middle_down {
            self.gesture_middle_down = false;
            let mut rel = EvdevBatch::new(DEV_REL_MOUSE, 2);
            rel.add(EV_KEY, BTN_MIDDLE, 0, ts).syn(ts);
            rel.flush(packets);
        }
    }

    fn reset_state(&mut self) {
        self.phase = Phase::Idle;
        self.three_finger.reset();
        self.primary_pointer_id = None;
        self.double_drag_moved = false;
        self.kinematics.reset_all();
        self.two.reset_accumulators();
        self.three.pointer_lifted = false;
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

fn emit_rel_delta(batch: &mut EvdevBatch, rx: i32, ry: i32, ts: i64) {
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

fn emit_click(batch: &mut EvdevBatch, button: u16, ts: i64) {
    batch.add(EV_KEY, button, 1, ts).syn(ts);
    batch.add(EV_KEY, button, 0, ts).syn(ts);
}
