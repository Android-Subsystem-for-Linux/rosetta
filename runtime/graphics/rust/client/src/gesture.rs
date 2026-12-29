//! Shared viewport coordinate mapping, long-press timer, and 3-finger gesture tracker reused by
//! both `MultitouchEngine` and `PointerEngine`.

use crate::evdev::{ABS_MAX, ABS_X, ABS_Y, DEV_ABS_MOUSE, EV_ABS, EV_KEY, EvdevBatch};
use crate::types::{
    DisplayInputEvent, GestureFeedback, PacketSink, TouchPoint, TouchVisual, UiEventSink,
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

const IME_BOTTOM_MARGIN_DP: f32 = 24.0;
const IME_TOP_MARGIN_DP: f32 = 16.0;
const IME_MIN_LINE_DP: f32 = 24.0;
const IME_MAX_CARET_BAND_DP: f32 = 64.0;
const IME_HYSTERESIS_PX: f32 = 4.0;
const MAX_IME_OCCLUDED_FRAC: f32 = 0.92;

const MM_PER_INCH: f32 = 25.4;
const MIN_PHONE_DPI: f32 = 80.0;
const MAX_PHONE_DPI: f32 = 800.0;
const MAX_DPI_ASPECT_RATIO: f32 = 1.35;

/// Viewport geometry & zoom/pan state shared by touch, pointer, stylus, and mouse mappers.
#[derive(Clone, Copy, Debug)]
pub struct Viewport {
    pub density: f32,
    pub xdpi: f32,
    pub ydpi: f32,
    pub width: i32,
    pub height: i32,
    pub zoom: f32,
    pub pan_x: f32,
    pub pan_y: f32,
    pub ime_occluded_frac: f32,
    pub ime_pan_y: f32,
}

impl Default for Viewport {
    fn default() -> Self {
        let density = 2.75;
        let dpi = density * 160.0;
        Self {
            density,
            xdpi: dpi,
            ydpi: dpi,
            width: 1,
            height: 1,
            zoom: 1.0,
            pan_x: 0.0,
            pan_y: 0.0,
            ime_occluded_frac: 0.0,
            ime_pan_y: 0.0,
        }
    }
}

impl Viewport {
    pub fn px_per_dp(&self) -> f32 {
        self.density.max(1.0)
    }

    pub fn set_metrics(&mut self, width: i32, height: i32, density: f32, xdpi: f32, ydpi: f32) {
        self.width = width.max(1);
        self.height = height.max(1);
        if density.is_finite() && density > 0.0 {
            self.density = density.clamp(0.5, 10.0);
        }
        let (sx, sy) = sanitize_physical_dpi(xdpi, ydpi, self.density);
        self.xdpi = sx;
        self.ydpi = sy;
    }

    pub fn px_per_mm_x(&self) -> f32 {
        (self.xdpi / MM_PER_INCH).max(1.0)
    }

    pub fn px_per_mm_y(&self) -> f32 {
        (self.ydpi / MM_PER_INCH).max(1.0)
    }

    pub fn px_per_mm(&self) -> f32 {
        (0.5 * (self.xdpi + self.ydpi) / MM_PER_INCH).max(1.0)
    }

    pub fn delta_mm(&self, dx_px: f32, dy_px: f32) -> (f32, f32) {
        (dx_px / self.px_per_mm_x(), dy_px / self.px_per_mm_y())
    }

    pub fn dist_mm(&self, dx_px: f32, dy_px: f32) -> f32 {
        let (mx, my) = self.delta_mm(dx_px, dy_px);
        mx.hypot(my)
    }

    pub fn max_pan_y_for(&self, zoom: f32) -> f32 {
        let visible_frac = (1.0 - self.ime_occluded_frac.clamp(0.0, MAX_IME_OCCLUDED_FRAC))
            .max(1.0 - MAX_IME_OCCLUDED_FRAC);
        (1.0 - visible_frac / zoom.max(1.0)).max(0.0)
    }

    pub fn max_pan_y(&self) -> f32 {
        self.max_pan_y_for(self.zoom)
    }

    pub fn effective_pan_y(&self) -> f32 {
        (self.pan_y + self.ime_pan_y).clamp(0.0, self.max_pan_y())
    }

    pub fn norm_x(&self, x: f32) -> i32 {
        let w = self.width.max(1) as f32;
        let norm = self.pan_x + (x / w) / self.zoom;
        (norm * ABS_MAX as f32).round().clamp(0.0, ABS_MAX as f32) as i32
    }

    pub fn norm_y_f32(&self, y: f32) -> f32 {
        let h = self.height.max(1) as f32;
        (self.effective_pan_y() + (y / h) / self.zoom).clamp(0.0, 1.0)
    }

    pub fn norm_y(&self, y: f32) -> i32 {
        (self.norm_y_f32(y) * ABS_MAX as f32)
            .round()
            .clamp(0.0, ABS_MAX as f32) as i32
    }

    pub fn update(&mut self, zoom: f32, pan_x: f32, pan_y: f32, ui: &mut dyn UiEventSink) {
        let prev_zoom = self.zoom;
        let prev_pan_x = self.pan_x;
        let prev_eff_y = self.effective_pan_y();

        let next_zoom = zoom.clamp(1.0, MAX_VIEWPORT_ZOOM);
        let max_pan_x = (1.0 - 1.0 / next_zoom).max(0.0);
        let max_pan_y = self.max_pan_y_for(next_zoom);
        let (next_pan_x, next_pan_y) = if next_zoom <= ZOOM_ACTIVE_EPS {
            (0.0, 0.0)
        } else {
            (pan_x.clamp(0.0, max_pan_x), pan_y.clamp(0.0, max_pan_y))
        };
        let next_ime_pan_y = if next_zoom > ZOOM_ACTIVE_EPS {
            // User manually panned/zoomed; absorb pan into base `pan_y` so auto-pan does not fight it.
            0.0
        } else {
            self.ime_pan_y.clamp(0.0, max_pan_y)
        };
        self.zoom = next_zoom;
        self.pan_x = next_pan_x;
        self.pan_y = next_pan_y;
        self.ime_pan_y = next_ime_pan_y;

        let next_eff_y = self.effective_pan_y();
        if (next_zoom - prev_zoom).abs() < 1e-5
            && (next_pan_x - prev_pan_x).abs() < 1e-5
            && (next_eff_y - prev_eff_y).abs() < 1e-5
        {
            return;
        }
        ui.emit_ui(DisplayInputEvent::ViewportChanged {
            zoom: self.zoom,
            pan_x: self.pan_x,
            pan_y: next_eff_y,
        });
    }

    pub fn reset_all(
        &mut self,
        preserve_ime: Option<(i32, i32, (f32, f32))>,
        ui: &mut dyn UiEventSink,
    ) {
        let prev_zoom = self.zoom;
        let prev_pan_x = self.pan_x;
        let prev_eff_y = self.effective_pan_y();
        self.zoom = 1.0;
        self.pan_x = 0.0;
        self.pan_y = 0.0;
        self.ime_occluded_frac = 0.0;
        self.ime_pan_y = 0.0;
        if let Some((occluded_bottom_px, cutout_top_px, cursor_range)) = preserve_ime {
            self.apply_ime_pan(occluded_bottom_px, cutout_top_px, Some(cursor_range));
        }
        let next_eff_y = self.effective_pan_y();
        if (prev_zoom - 1.0).abs() >= 1e-5
            || prev_pan_x.abs() >= 1e-5
            || (next_eff_y - prev_eff_y).abs() >= 1e-5
        {
            ui.emit_ui(DisplayInputEvent::ViewportChanged {
                zoom: 1.0,
                pan_x: 0.0,
                pan_y: next_eff_y,
            });
        }
    }

    pub fn set_zoom_centered(&mut self, zoom: f32, ui: &mut dyn UiEventSink) {
        let target = zoom.clamp(1.0, MAX_VIEWPORT_ZOOM);
        if target <= ZOOM_ACTIVE_EPS {
            self.update(1.0, 0.0, 0.0, ui);
            return;
        }
        let cx = self.pan_x + 0.5 / self.zoom;
        let cy = self.effective_pan_y() + 0.5 / self.zoom;
        self.update(target, cx - 0.5 / target, cy - 0.5 / target, ui);
    }

    fn apply_ime_pan(
        &mut self,
        occluded_bottom_px: i32,
        cutout_top_px: i32,
        cursor_range: Option<(f32, f32)>,
    ) {
        let h = self.height.max(1) as f32;
        if occluded_bottom_px <= 0 {
            self.ime_occluded_frac = 0.0;
            self.ime_pan_y = 0.0;
            self.pan_y = self.pan_y.clamp(0.0, self.max_pan_y());
            return;
        }
        let d = self.px_per_dp();
        let occ_px = (occluded_bottom_px as f32).clamp(0.0, h * MAX_IME_OCCLUDED_FRAC);
        self.ime_occluded_frac = occ_px / h;
        let max_y = self.max_pan_y();
        self.pan_y = self.pan_y.clamp(0.0, max_y);
        let max_ime_pan = (max_y - self.pan_y).max(0.0);

        let target = match cursor_range {
            Some((raw_top, raw_bottom)) if raw_top.is_finite() && raw_bottom.is_finite() => {
                let min_line = (IME_MIN_LINE_DP * d / h).min(0.15);
                let max_band = (IME_MAX_CARET_BAND_DP * d / h).max(min_line);
                let c_bottom = raw_bottom.max(raw_top + min_line).clamp(0.0, 1.0);
                let c_top = raw_top.clamp(0.0, c_bottom).max(c_bottom - max_band);

                let visible_bottom = h - occ_px;
                let visible_top = (cutout_top_px.max(0) as f32) + IME_TOP_MARGIN_DP * d;
                let bottom_margin = IME_BOTTOM_MARGIN_DP * d;

                let screen_bottom = (c_bottom - self.pan_y) * self.zoom * h;
                let screen_top = (c_top - self.pan_y) * self.zoom * h;
                let overflow_px = (screen_bottom + bottom_margin) - visible_bottom;
                if overflow_px <= 0.0 {
                    0.0
                } else {
                    let max_preserve_top = (screen_top - visible_top).max(0.0);
                    let shift_px = overflow_px.min(max_preserve_top);
                    (shift_px / (self.zoom * h)).clamp(0.0, max_ime_pan)
                }
            }
            _ => 0.0,
        };

        let delta_px = ((target - self.ime_pan_y) * self.zoom * h).abs();
        self.ime_pan_y = if target <= 1e-5 || delta_px >= IME_HYSTERESIS_PX {
            target
        } else {
            self.ime_pan_y.min(max_ime_pan)
        };
    }

    /// Updates automatic vertical IME pan so `cursor_range` (`[top_norm, bottom_norm]`) remains
    /// clearly visible above the bottom `occluded_bottom_px` band (soft keyboard + extra keys).
    pub fn update_ime_pan(
        &mut self,
        occluded_bottom_px: i32,
        cutout_top_px: i32,
        cursor_range: Option<(f32, f32)>,
        ui: &mut dyn UiEventSink,
    ) {
        let prev_eff_y = self.effective_pan_y();
        self.apply_ime_pan(occluded_bottom_px, cutout_top_px, cursor_range);
        let next_eff_y = self.effective_pan_y();
        if (next_eff_y - prev_eff_y).abs() >= 1e-5 {
            ui.emit_ui(DisplayInputEvent::ViewportChanged {
                zoom: self.zoom,
                pan_x: self.pan_x,
                pan_y: next_eff_y,
            });
        }
    }
}

/// Validates physical `(xdpi, ydpi)` into `[80, 800]` with aspect-ratio consistency, falling back
/// to `density * 160` when OEM `DisplayMetrics` report bogus or non-finite values.
pub fn sanitize_physical_dpi(xdpi: f32, ydpi: f32, density: f32) -> (f32, f32) {
    let fallback = (density.max(0.5) * 160.0).clamp(MIN_PHONE_DPI, MAX_PHONE_DPI);
    let x_ok = xdpi.is_finite() && (MIN_PHONE_DPI..=MAX_PHONE_DPI).contains(&xdpi);
    let y_ok = ydpi.is_finite() && (MIN_PHONE_DPI..=MAX_PHONE_DPI).contains(&ydpi);
    match (x_ok, y_ok) {
        (true, true) => {
            let ratio = (xdpi / ydpi).max(ydpi / xdpi);
            if ratio <= MAX_DPI_ASPECT_RATIO {
                (xdpi, ydpi)
            } else {
                (fallback, fallback)
            }
        }
        _ => (fallback, fallback),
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
    ui.emit_ui(DisplayInputEvent::TouchVisual {
        kind: TouchVisual::RightClick,
        x,
        y,
    });
    ui.emit_ui(DisplayInputEvent::GestureFeedback {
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
        ui.emit_ui(DisplayInputEvent::TouchVisual {
            kind: TouchVisual::LongPressStart,
            x,
            y,
        });
    }

    pub fn cancel(&mut self, ui: &mut dyn UiEventSink) {
        if let Some(lp) = self.pending.take() {
            ui.emit_ui(DisplayInputEvent::TouchVisual {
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
        pointer_lifted: bool,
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
            pointer_lifted: false,
        };
    }

    pub fn on_pointer_up(&mut self, remaining_count: usize) {
        if remaining_count < 3
            && let ThreeFingerState::Pending {
                ref mut pointer_lifted,
                ..
            } = self.state
        {
            *pointer_lifted = true;
        }
    }

    pub fn on_move(
        &mut self,
        points: &[TouchPoint],
        viewport: &Viewport,
    ) -> Option<ThreeFingerSwipe> {
        if points.len() < 3 {
            return None;
        }
        if let ThreeFingerState::Pending {
            start_cx,
            start_cy,
            ref mut moved_past_tap_slop,
            pointer_lifted,
            ..
        } = self.state
        {
            if pointer_lifted {
                return None;
            }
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
            ui.emit_ui(DisplayInputEvent::ThreeFingerTap);
        }
        self.state = ThreeFingerState::Inactive;
    }

    pub fn reset(&mut self) {
        self.state = ThreeFingerState::Inactive;
    }
}
