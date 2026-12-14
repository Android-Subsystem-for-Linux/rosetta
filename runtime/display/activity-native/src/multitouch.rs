//! Shared viewport coordinate mapping plus 10-point direct multitouch state machine
//! (`TouchMode::Multitouch`), including one-shot right-click, 3-finger gestures (tap -> IME,
//! swipe up -> Overview/Super, swipe left/right -> window switch), and optional stationary
//! long-press right-click (default OFF).

use crate::evdev::{
    ABS_MAX, ABS_MT_POSITION_X, ABS_MT_POSITION_Y, ABS_MT_SLOT, ABS_MT_TRACKING_ID, ABS_X, ABS_Y,
    BTN_RIGHT, BTN_TOUCH, DEV_ABS_MOUSE, DEV_TOUCH, EV_ABS, EV_KEY, EvdevBatch, MAX_TOUCH_SLOTS,
};
use crate::types::{
    ActivityUiEvent, GestureFeedback, MOTION_ACTION_CANCEL, MOTION_ACTION_DOWN, MOTION_ACTION_MOVE,
    MOTION_ACTION_POINTER_DOWN, MOTION_ACTION_POINTER_UP, MOTION_ACTION_UP, MotionSample,
    PacketSink, TouchPoint, TouchVisual, UiEventSink,
};

pub const MAX_VIEWPORT_ZOOM: f32 = 4.0;
pub const ZOOM_ACTIVE_EPS: f32 = 1.02;
pub const ZOOM_SNAP_EPS: f32 = 1.03;

pub const THREE_FINGER_TAP_TIMEOUT_MS: i64 = 320;
pub const THREE_FINGER_SLOP_DP: f32 = 18.0;
pub const THREE_FINGER_SWIPE_DP: f32 = 42.0;

const MT_LONG_PRESS_MS: i64 = 450;
const MT_LONG_PRESS_SLOP_DP: f32 = 10.0;

/// 3-finger swipe outcome emitted to `InputEngine` for desktop shortcut synthesis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreeFingerSwipe {
    Overview,
    NotificationPanel,
    NextWindow,
    PrevWindow,
}

/// Viewport geometry & zoom/pan state shared by touch, pointer, and mouse mappers.
#[derive(Clone, Copy, Debug)]
pub struct Viewport {
    pub density: f32,
    pub width: i32,
    pub height: i32,
    pub zoom: f32,
    pub pan_x: f32,
    pub pan_y: f32,
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            density: 2.75,
            width: 1,
            height: 1,
            zoom: 1.0,
            pan_x: 0.0,
            pan_y: 0.0,
        }
    }
}

impl Viewport {
    pub fn px_per_dp(&self) -> f32 {
        self.density.max(1.0)
    }

    pub fn norm_x(&self, x: f32) -> i32 {
        let w = self.width.max(1) as f32;
        let norm = self.pan_x + (x / w) / self.zoom;
        (norm * ABS_MAX as f32).round().clamp(0.0, ABS_MAX as f32) as i32
    }

    pub fn norm_y(&self, y: f32) -> i32 {
        let h = self.height.max(1) as f32;
        let norm = self.pan_y + (y / h) / self.zoom;
        (norm * ABS_MAX as f32).round().clamp(0.0, ABS_MAX as f32) as i32
    }

    pub fn update(&mut self, zoom: f32, pan_x: f32, pan_y: f32, ui: &mut dyn UiEventSink) {
        let next_zoom = zoom.clamp(1.0, MAX_VIEWPORT_ZOOM);
        let max_pan = (1.0 - 1.0 / next_zoom).max(0.0);
        let (next_pan_x, next_pan_y) = if next_zoom <= ZOOM_ACTIVE_EPS {
            (0.0, 0.0)
        } else {
            (pan_x.clamp(0.0, max_pan), pan_y.clamp(0.0, max_pan))
        };
        if (next_zoom - self.zoom).abs() < f32::EPSILON
            && (next_pan_x - self.pan_x).abs() < f32::EPSILON
            && (next_pan_y - self.pan_y).abs() < f32::EPSILON
        {
            return;
        }
        self.zoom = next_zoom;
        self.pan_x = next_pan_x;
        self.pan_y = next_pan_y;
        ui.emit_ui(ActivityUiEvent::ViewportChanged {
            zoom: next_zoom,
            pan_x: next_pan_x,
            pan_y: next_pan_y,
        });
    }

    pub fn set_zoom_centered(&mut self, zoom: f32, ui: &mut dyn UiEventSink) {
        let target = zoom.clamp(1.0, MAX_VIEWPORT_ZOOM);
        if target <= ZOOM_ACTIVE_EPS {
            self.update(1.0, 0.0, 0.0, ui);
            return;
        }
        let cx = self.pan_x + 0.5 / self.zoom;
        let cy = self.pan_y + 0.5 / self.zoom;
        self.update(target, cx - 0.5 / target, cy - 0.5 / target, ui);
    }
}

pub fn centroid(points: &[TouchPoint], exclude_index: Option<usize>) -> (f32, f32) {
    let mut sx = 0.0f32;
    let mut sy = 0.0f32;
    let mut count = 0usize;
    for (i, p) in points.iter().enumerate() {
        if Some(i) != exclude_index {
            sx += p.x;
            sy += p.y;
            count += 1;
        }
    }
    if count > 0 {
        (sx / count as f32, sy / count as f32)
    } else {
        (0.0, 0.0)
    }
}

/// Evaluates whether 3-finger centroid displacement has crossed the directional swipe threshold.
pub fn classify_three_finger_swipe(dx: f32, dy: f32, px_per_dp: f32) -> Option<ThreeFingerSwipe> {
    let dist = dx.hypot(dy);
    if dist <= THREE_FINGER_SWIPE_DP * px_per_dp {
        return None;
    }
    if dy < 0.0 && dy.abs() > dx.abs() * 1.25 {
        Some(ThreeFingerSwipe::Overview)
    } else if dy > 0.0 && dy.abs() > dx.abs() * 1.25 {
        Some(ThreeFingerSwipe::NotificationPanel)
    } else if dx.abs() > dy.abs() * 1.25 {
        if dx > 0.0 {
            Some(ThreeFingerSwipe::NextWindow)
        } else {
            Some(ThreeFingerSwipe::PrevWindow)
        }
    } else {
        None
    }
}

/// Emits an absolute mouse move + single button click on `DEV_ABS_MOUSE`.
pub fn emit_abs_click(
    viewport: &Viewport,
    x: f32,
    y: f32,
    button: u16,
    time_ms: i64,
    packets: &mut dyn PacketSink,
) {
    let mut batch = EvdevBatch::new(DEV_ABS_MOUSE, 8);
    batch.add(EV_ABS, ABS_X, viewport.norm_x(x), time_ms);
    batch.add(EV_ABS, ABS_Y, viewport.norm_y(y), time_ms);
    batch.syn(time_ms);
    batch.add(EV_KEY, button, 1, time_ms).syn(time_ms);
    batch.add(EV_KEY, button, 0, time_ms).syn(time_ms);
    batch.flush(packets);
}

#[derive(Clone, Copy, Debug)]
enum ThreeFingerPhase {
    Inactive,
    Pending {
        start_ms: i64,
        start_cx: f32,
        start_cy: f32,
        moved_past_tap_slop: bool,
    },
    Consumed,
}

#[derive(Clone, Copy, Debug)]
struct PendingLongPress {
    deadline_ms: i64,
    x: f32,
    y: f32,
}

pub struct MultitouchEngine {
    slots: [i32; MAX_TOUCH_SLOTS],
    primary_slot: Option<usize>,
    next_tracking_id: i32,
    long_press_enabled: bool,
    pending_long_press: Option<PendingLongPress>,
    three_finger: ThreeFingerPhase,
    suppress_until_up: bool,
}

impl Default for MultitouchEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl MultitouchEngine {
    pub fn new() -> Self {
        Self {
            slots: [-1; MAX_TOUCH_SLOTS],
            primary_slot: None,
            next_tracking_id: 1,
            long_press_enabled: false,
            pending_long_press: None,
            three_finger: ThreeFingerPhase::Inactive,
            suppress_until_up: false,
        }
    }

    pub fn set_long_press_enabled(&mut self, enabled: bool, ui: &mut dyn UiEventSink) {
        self.long_press_enabled = enabled;
        if !enabled {
            self.cancel_long_press(ui);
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
        self.cancel_touches(now_ms, packets);
        self.suppress_until_up = true;
        emit_abs_click(viewport, lp.x, lp.y, BTN_RIGHT, now_ms, packets);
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
        sample: MotionSample<'_>,
        viewport: &Viewport,
        one_shot_right_click: &mut bool,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) -> Option<ThreeFingerSwipe> {
        if self.suppress_until_up {
            if matches!(sample.action, MOTION_ACTION_UP | MOTION_ACTION_CANCEL) {
                self.suppress_until_up = false;
            }
            return None;
        }

        if sample.action == MOTION_ACTION_DOWN && *one_shot_right_click {
            *one_shot_right_click = false;
            self.suppress_until_up = true;
            if let Some(p) = sample.points.first() {
                emit_abs_click(viewport, p.x, p.y, BTN_RIGHT, sample.time_ms, packets);
                ui.emit_ui(ActivityUiEvent::TouchVisual {
                    kind: TouchVisual::RightClick,
                    x: p.x,
                    y: p.y,
                });
                ui.emit_ui(ActivityUiEvent::GestureFeedback {
                    feedback: GestureFeedback::RightClick,
                });
            }
            ui.emit_ui(ActivityUiEvent::OneShotRightClickChanged { armed: false });
            return None;
        }

        if !matches!(self.three_finger, ThreeFingerPhase::Inactive) {
            return self.handle_three_finger(sample, viewport, ui);
        }

        if sample.action == MOTION_ACTION_POINTER_DOWN && sample.points.len() >= 3 {
            self.cancel_long_press(ui);
            self.cancel_touches(sample.time_ms, packets);
            let (cx, cy) = centroid(sample.points, None);
            self.three_finger = ThreeFingerPhase::Pending {
                start_ms: sample.time_ms,
                start_cx: cx,
                start_cy: cy,
                moved_past_tap_slop: false,
            };
            return None;
        }

        self.process_touch_slots(sample, viewport, packets, ui);
        None
    }

    pub fn cancel_all(
        &mut self,
        time_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        self.cancel_long_press(ui);
        self.cancel_touches(time_ms, packets);
        self.three_finger = ThreeFingerPhase::Inactive;
        self.suppress_until_up = false;
    }

    fn handle_three_finger(
        &mut self,
        sample: MotionSample<'_>,
        viewport: &Viewport,
        ui: &mut dyn UiEventSink,
    ) -> Option<ThreeFingerSwipe> {
        match sample.action {
            MOTION_ACTION_MOVE => {
                if let ThreeFingerPhase::Pending {
                    start_cx,
                    start_cy,
                    ref mut moved_past_tap_slop,
                    ..
                } = self.three_finger
                {
                    let (cx, cy) = centroid(sample.points, None);
                    let dx = cx - start_cx;
                    let dy = cy - start_cy;
                    let d = viewport.px_per_dp();
                    if dx.hypot(dy) > THREE_FINGER_SLOP_DP * d {
                        *moved_past_tap_slop = true;
                    }
                    if let Some(swipe) = classify_three_finger_swipe(dx, dy, d) {
                        self.three_finger = ThreeFingerPhase::Consumed;
                        return Some(swipe);
                    }
                }
            }
            MOTION_ACTION_UP => {
                if let ThreeFingerPhase::Pending {
                    start_ms,
                    moved_past_tap_slop,
                    ..
                } = self.three_finger
                    && !moved_past_tap_slop
                    && (sample.time_ms - start_ms) <= THREE_FINGER_TAP_TIMEOUT_MS
                {
                    ui.emit_ui(ActivityUiEvent::ThreeFingerTap);
                }
                self.three_finger = ThreeFingerPhase::Inactive;
            }
            MOTION_ACTION_CANCEL => {
                self.three_finger = ThreeFingerPhase::Inactive;
            }
            _ => {}
        }
        None
    }

    fn process_touch_slots(
        &mut self,
        sample: MotionSample<'_>,
        viewport: &Viewport,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        let ts = sample.time_ms;
        let mut batch = EvdevBatch::new(DEV_TOUCH, sample.points.len() * 4 + 6);
        match sample.action {
            MOTION_ACTION_DOWN | MOTION_ACTION_POINTER_DOWN => {
                let Some(p) = sample.points.get(sample.action_index) else {
                    return;
                };
                if sample.action == MOTION_ACTION_POINTER_DOWN {
                    self.cancel_long_press(ui);
                }
                let was_empty = self.active_count() == 0;
                if let Some(slot) = self.allocate_slot(p.id) {
                    let nx = viewport.norm_x(p.x);
                    let ny = viewport.norm_y(p.y);
                    let tid = self.alloc_tracking_id();
                    batch.add(EV_ABS, ABS_MT_SLOT, slot as i32, ts);
                    batch.add(EV_ABS, ABS_MT_TRACKING_ID, tid, ts);
                    batch.add(EV_ABS, ABS_MT_POSITION_X, nx, ts);
                    batch.add(EV_ABS, ABS_MT_POSITION_Y, ny, ts);
                    if was_empty {
                        self.primary_slot = Some(slot);
                        batch.add(EV_KEY, BTN_TOUCH, 1, ts);
                        batch.add(EV_ABS, ABS_X, nx, ts);
                        batch.add(EV_ABS, ABS_Y, ny, ts);
                        if self.long_press_enabled {
                            self.pending_long_press = Some(PendingLongPress {
                                deadline_ms: ts + MT_LONG_PRESS_MS,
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
                }
            }
            MOTION_ACTION_MOVE => {
                if let (Some(lp), Some(p)) = (self.pending_long_press, sample.points.first())
                    && (p.x - lp.x).hypot(p.y - lp.y) > MT_LONG_PRESS_SLOP_DP * viewport.px_per_dp()
                {
                    self.cancel_long_press(ui);
                }
                let mut primary_xy: Option<(i32, i32)> = None;
                for p in sample.points {
                    if let Some(slot) = self.find_slot(p.id) {
                        let nx = viewport.norm_x(p.x);
                        let ny = viewport.norm_y(p.y);
                        batch.add(EV_ABS, ABS_MT_SLOT, slot as i32, ts);
                        batch.add(EV_ABS, ABS_MT_POSITION_X, nx, ts);
                        batch.add(EV_ABS, ABS_MT_POSITION_Y, ny, ts);
                        if self.primary_slot == Some(slot) {
                            primary_xy = Some((nx, ny));
                        }
                    }
                }
                if let Some((px, py)) = primary_xy {
                    batch.add(EV_ABS, ABS_X, px, ts);
                    batch.add(EV_ABS, ABS_Y, py, ts);
                }
            }
            MOTION_ACTION_POINTER_UP | MOTION_ACTION_UP => {
                self.cancel_long_press(ui);
                let Some(p) = sample.points.get(sample.action_index) else {
                    return;
                };
                if let Some(slot) = self.find_slot(p.id) {
                    batch.add(EV_ABS, ABS_MT_SLOT, slot as i32, ts);
                    batch.add(EV_ABS, ABS_MT_TRACKING_ID, -1, ts);
                    self.slots[slot] = -1;
                    if self.active_count() == 0 {
                        self.primary_slot = None;
                        batch.add(EV_KEY, BTN_TOUCH, 0, ts);
                    } else if self.primary_slot == Some(slot) {
                        self.primary_slot = self.slots.iter().position(|&id| id != -1);
                    }
                }
            }
            MOTION_ACTION_CANCEL => {
                self.cancel_long_press(ui);
                self.append_cancel_touches(&mut batch, ts);
            }
            _ => return,
        }
        if !batch.is_empty() {
            batch.syn(ts);
            batch.flush(packets);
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

    fn cancel_touches(&mut self, ts: i64, packets: &mut dyn PacketSink) {
        let mut batch = EvdevBatch::new(DEV_TOUCH, MAX_TOUCH_SLOTS * 2 + 2);
        self.append_cancel_touches(&mut batch, ts);
        if !batch.is_empty() {
            batch.syn(ts);
            batch.flush(packets);
        }
    }

    fn append_cancel_touches(&mut self, batch: &mut EvdevBatch, ts: i64) {
        let mut had_any = false;
        for (slot, id) in self.slots.iter_mut().enumerate() {
            if *id != -1 {
                batch.add(EV_ABS, ABS_MT_SLOT, slot as i32, ts);
                batch.add(EV_ABS, ABS_MT_TRACKING_ID, -1, ts);
                *id = -1;
                had_any = true;
            }
        }
        if had_any {
            self.primary_slot = None;
            batch.add(EV_KEY, BTN_TOUCH, 0, ts);
        }
    }

    fn active_count(&self) -> usize {
        self.slots.iter().filter(|&&id| id != -1).count()
    }

    fn alloc_tracking_id(&mut self) -> i32 {
        let id = self.next_tracking_id;
        self.next_tracking_id = if id >= ABS_MAX { 1 } else { id + 1 };
        id
    }

    fn allocate_slot(&mut self, pointer_id: i32) -> Option<usize> {
        if let Some(existing) = self.find_slot(pointer_id) {
            return Some(existing);
        }
        for (i, id) in self.slots.iter_mut().enumerate() {
            if *id == -1 {
                *id = pointer_id;
                return Some(i);
            }
        }
        None
    }

    fn find_slot(&self, pointer_id: i32) -> Option<usize> {
        self.slots.iter().position(|&id| id == pointer_id)
    }
}
