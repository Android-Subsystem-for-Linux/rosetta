//! Shared viewport coordinate mapping, long-press timer, and 3-finger gesture tracker reused by
//! both `MultitouchEngine` and `PointerEngine`.

use crate::evdev::{ABS_MAX, ABS_X, ABS_Y, DEV_ABS_MOUSE, EV_ABS, EV_KEY, EvdevBatch};
use crate::types::{
    ActivityUiEvent, GestureFeedback, PacketSink, TouchPoint, TouchVisual, UiEventSink,
};

pub const MAX_VIEWPORT_ZOOM: f32 = 4.0;
pub const ZOOM_ACTIVE_EPS: f32 = 1.02;
pub const ZOOM_SNAP_EPS: f32 = 1.03;

pub const THREE_FINGER_TAP_TIMEOUT_MS: i64 = 320;
pub const THREE_FINGER_SLOP_DP: f32 = 18.0;
pub const THREE_FINGER_SWIPE_DP: f32 = 42.0;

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

pub fn emit_right_click_ui(x: f32, y: f32, ui: &mut dyn UiEventSink) {
    ui.emit_ui(ActivityUiEvent::TouchVisual {
        kind: TouchVisual::RightClick,
        x,
        y,
    });
    ui.emit_ui(ActivityUiEvent::GestureFeedback {
        feedback: GestureFeedback::RightClick,
    });
}

#[derive(Clone, Copy, Debug)]
pub struct LongPressEntry<T: Copy = ()> {
    pub deadline_ms: i64,
    pub x: f32,
    pub y: f32,
    pub payload: T,
}

/// Deadline-driven long-press timer shared by direct multitouch and pointer gesture recognizers.
#[derive(Clone, Copy, Debug)]
pub struct LongPressTimer<T: Copy = ()> {
    pending: Option<LongPressEntry<T>>,
}

impl<T: Copy> Default for LongPressTimer<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Copy> LongPressTimer<T> {
    pub fn new() -> Self {
        Self { pending: None }
    }

    pub fn next_deadline_ms(&self) -> Option<i64> {
        self.pending.map(|lp| lp.deadline_ms)
    }

    pub fn arm(&mut self, deadline_ms: i64, x: f32, y: f32, payload: T, ui: &mut dyn UiEventSink) {
        self.pending = Some(LongPressEntry {
            deadline_ms,
            x,
            y,
            payload,
        });
        ui.emit_ui(ActivityUiEvent::TouchVisual {
            kind: TouchVisual::LongPressStart,
            x,
            y,
        });
    }

    pub fn cancel(&mut self, ui: &mut dyn UiEventSink) {
        if let Some(lp) = self.pending.take() {
            ui.emit_ui(ActivityUiEvent::TouchVisual {
                kind: TouchVisual::LongPressCancel,
                x: lp.x,
                y: lp.y,
            });
        }
    }

    pub fn cancel_if_moved(&mut self, p: TouchPoint, max_dist_px: f32, ui: &mut dyn UiEventSink) {
        if let Some(lp) = self.pending
            && (p.x - lp.x).hypot(p.y - lp.y) > max_dist_px
        {
            self.cancel(ui);
        }
    }

    pub fn take_if_expired(&mut self, now_ms: i64) -> Option<LongPressEntry<T>> {
        let lp = self.pending?;
        if now_ms < lp.deadline_ms {
            return None;
        }
        self.pending = None;
        Some(lp)
    }
}

#[derive(Clone, Copy, Debug, Default)]
enum ThreeFingerState {
    #[default]
    Inactive,
    Pending {
        start_ms: i64,
        start_cx: f32,
        start_cy: f32,
        moved_past_tap_slop: bool,
    },
    Consumed,
}

/// Shared 3-finger tap/swipe recognizer used in both multitouch and pointer/touchpad modes.
#[derive(Clone, Copy, Debug, Default)]
pub struct ThreeFingerTracker {
    state: ThreeFingerState,
}

impl ThreeFingerTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_active(&self) -> bool {
        !matches!(self.state, ThreeFingerState::Inactive)
    }

    pub fn start(&mut self, points: &[TouchPoint], time_ms: i64) {
        let (cx, cy) = centroid(points, None);
        self.state = ThreeFingerState::Pending {
            start_ms: time_ms,
            start_cx: cx,
            start_cy: cy,
            moved_past_tap_slop: false,
        };
    }

    pub fn on_move(
        &mut self,
        points: &[TouchPoint],
        viewport: &Viewport,
    ) -> Option<ThreeFingerSwipe> {
        if let ThreeFingerState::Pending {
            start_cx,
            start_cy,
            ref mut moved_past_tap_slop,
            ..
        } = self.state
        {
            let (cx, cy) = centroid(points, None);
            let dx = cx - start_cx;
            let dy = cy - start_cy;
            let d = viewport.px_per_dp();
            if dx.hypot(dy) > THREE_FINGER_SLOP_DP * d {
                *moved_past_tap_slop = true;
            }
            if let Some(swipe) = classify_three_finger_swipe(dx, dy, d) {
                self.state = ThreeFingerState::Consumed;
                return Some(swipe);
            }
        }
        None
    }

    pub fn finish_up(&mut self, time_ms: i64, ui: &mut dyn UiEventSink) {
        if let ThreeFingerState::Pending {
            start_ms,
            moved_past_tap_slop,
            ..
        } = self.state
            && !moved_past_tap_slop
            && (time_ms - start_ms) <= THREE_FINGER_TAP_TIMEOUT_MS
        {
            ui.emit_ui(ActivityUiEvent::ThreeFingerTap);
        }
        self.state = ThreeFingerState::Inactive;
    }

    pub fn reset(&mut self) {
        self.state = ThreeFingerState::Inactive;
    }
}
