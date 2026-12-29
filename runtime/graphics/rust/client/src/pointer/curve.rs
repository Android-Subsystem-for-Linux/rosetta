//! Physical-millimeter EMA velocity filter (`tau = 20 ms`), two-knee Hermite acceleration curve,
//! and subpixel remainder accumulator shared by `PointerEngine`, `CapturedTouchpadTracker`, and
//! ExpressKeys MMB pen drag.

/// Exponential moving average time constant for physical finger velocity (milliseconds).
pub const EMA_TAU_MS: f32 = 20.0;
/// Idle gap after which the smoothed velocity resets to zero (milliseconds).
pub const EMA_IDLE_RESET_MS: i64 = 80;
/// Baseline cursor counts per physical millimeter before acceleration and sensitivity scaling.
pub const BASE_COUNTS_PER_MM: f32 = 10.5;

const KNEE1_LOW_MM_S: f32 = 15.0;
const KNEE1_HIGH_MM_S: f32 = 65.0;
const KNEE2_HIGH_MM_S: f32 = 220.0;

const GAIN_LOW: f32 = 0.70;
const GAIN_MID: f32 = 1.45;
const GAIN_HIGH: f32 = 3.00;

/// C1-continuous cubic Hermite interpolation (`smoothstep`) over `[0, 1]`.
#[inline]
fn hermite_smoothstep(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Evaluates the two-knee Hermite pointer acceleration multiplier for finger speed in `mm/s`.
pub fn two_knee_hermite_accel(speed_mm_s: f32) -> f32 {
    if !speed_mm_s.is_finite() || speed_mm_s <= KNEE1_LOW_MM_S {
        return GAIN_LOW;
    }
    if speed_mm_s <= KNEE1_HIGH_MM_S {
        let t = (speed_mm_s - KNEE1_LOW_MM_S) / (KNEE1_HIGH_MM_S - KNEE1_LOW_MM_S);
        GAIN_LOW + hermite_smoothstep(t) * (GAIN_MID - GAIN_LOW)
    } else if speed_mm_s <= KNEE2_HIGH_MM_S {
        let t = (speed_mm_s - KNEE1_HIGH_MM_S) / (KNEE2_HIGH_MM_S - KNEE1_HIGH_MM_S);
        GAIN_MID + hermite_smoothstep(t) * (GAIN_HIGH - GAIN_MID)
    } else {
        GAIN_HIGH
    }
}

/// Stateful relative cursor kinematics preserving EMA velocity and fractional subpixel remainders.
#[derive(Clone, Copy, Debug, Default)]
pub struct CursorKinematics {
    ema_speed_mm_s: f32,
    last_move_ms: Option<i64>,
    rem_x: f32,
    rem_y: f32,
}

impl CursorKinematics {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn ema_speed_mm_s(&self) -> f32 {
        self.ema_speed_mm_s
    }

    pub fn anchor_time(&mut self, ts_ms: i64) {
        self.ema_speed_mm_s = 0.0;
        self.last_move_ms = Some(ts_ms);
    }

    pub fn reset_velocity(&mut self) {
        self.ema_speed_mm_s = 0.0;
        self.last_move_ms = None;
    }

    pub fn reset_all(&mut self) {
        self.ema_speed_mm_s = 0.0;
        self.last_move_ms = None;
        self.rem_x = 0.0;
        self.rem_y = 0.0;
    }

    /// Integrates one physical-mm movement delta with `tau = 20 ms` EMA velocity smoothing,
    /// two-knee Hermite acceleration, sensitivity, and viewport-zoom compensation.
    pub fn step_mm(
        &mut self,
        dx_mm: f32,
        dy_mm: f32,
        ts_ms: i64,
        sensitivity: f32,
        zoom: f32,
    ) -> (i32, i32) {
        if !dx_mm.is_finite() || !dy_mm.is_finite() {
            return (0, 0);
        }
        let dist_mm = dx_mm.hypot(dy_mm);
        match self.last_move_ms {
            None => {
                self.ema_speed_mm_s = 0.0;
                self.last_move_ms = Some(ts_ms);
            }
            Some(prev_ms) => {
                let dt_ms = ts_ms.saturating_sub(prev_ms);
                if dt_ms >= EMA_IDLE_RESET_MS {
                    self.ema_speed_mm_s = 0.0;
                    self.last_move_ms = Some(ts_ms);
                } else if dt_ms > 0 {
                    let dt_f = dt_ms as f32;
                    let inst_speed = dist_mm * (1000.0 / dt_f);
                    let alpha = 1.0 - (-dt_f / EMA_TAU_MS).exp();
                    let next = self.ema_speed_mm_s + alpha * (inst_speed - self.ema_speed_mm_s);
                    self.ema_speed_mm_s = if next.is_finite() { next.max(0.0) } else { 0.0 };
                    self.last_move_ms = Some(ts_ms);
                }
                // Guard `dt_ms <= 0`: skip velocity update so division by zero / NaN cannot occur,
                // while still integrating `(dx_mm, dy_mm)` with the previous finite velocity.
            }
        }
        let sens = if sensitivity.is_finite() {
            sensitivity.clamp(0.3, 3.0)
        } else {
            1.0
        };
        let inv_zoom = 1.0 / zoom.max(1.0).sqrt();
        let gain =
            BASE_COUNTS_PER_MM * sens * two_knee_hermite_accel(self.ema_speed_mm_s) * inv_zoom;
        self.accumulate(dx_mm * gain, dy_mm * gain)
    }

    /// Integrates a linear physical-mm delta (no acceleration curve) while preserving subpixels.
    pub fn step_linear_mm(&mut self, dx_mm: f32, dy_mm: f32, sensitivity: f32) -> (i32, i32) {
        if !dx_mm.is_finite() || !dy_mm.is_finite() {
            return (0, 0);
        }
        let sens = if sensitivity.is_finite() {
            sensitivity.clamp(0.3, 3.0)
        } else {
            1.0
        };
        let gain = BASE_COUNTS_PER_MM * sens;
        self.accumulate(dx_mm * gain, dy_mm * gain)
    }

    fn accumulate(&mut self, raw_x: f32, raw_y: f32) -> (i32, i32) {
        if !raw_x.is_finite() || !raw_y.is_finite() {
            return (0, 0);
        }
        self.rem_x += raw_x;
        self.rem_y += raw_y;
        let rx = self.rem_x.trunc() as i32;
        let ry = self.rem_y.trunc() as i32;
        self.rem_x -= rx as f32;
        self.rem_y -= ry as f32;
        (rx, ry)
    }
}
