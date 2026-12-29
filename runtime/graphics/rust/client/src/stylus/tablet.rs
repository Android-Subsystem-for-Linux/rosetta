//! Graphics tablet active-area mapper (`DEV_GRAPHICS_TABLET`, `event5`) and spherical stylus
//! tilt conversion (`AXIS_TILT` + `AXIS_ORIENTATION` -> Linux `ABS_TILT_X`/`ABS_TILT_Y`).

use crate::evdev::{ABS_MAX, TILT_MAX};
use crate::gesture::Viewport;
use crate::types::{TabletActiveArea, TabletConfig, TabletMode};

const MIN_AREA_SCALE: f32 = 0.25;
const MAX_AREA_SCALE: f32 = 1.0;

/// Converts Android spherical `(tilt, orientation)` radians into Linux evdev `(tilt_x, tilt_y)`
/// degrees clamped to `-TILT_MAX..=TILT_MAX` (`-90..=90`), with optional 180° left-handed flip.
pub fn spherical_tilt_deg(tilt_rad: f32, orientation_rad: f32, left_handed: bool) -> (i32, i32) {
    if !tilt_rad.is_finite() || !orientation_rad.is_finite() {
        return (0, 0);
    }
    let sin_t = tilt_rad.sin();
    let cos_t = tilt_rad.cos();
    let sin_o = orientation_rad.sin();
    let cos_o = orientation_rad.cos();
    let mut tx = (sin_t * sin_o).atan2(cos_t).to_degrees().round() as i32;
    let mut ty = (-sin_t * cos_o).atan2(cos_t).to_degrees().round() as i32;
    if left_handed {
        tx = -tx;
        ty = -ty;
    }
    (tx.clamp(-TILT_MAX, TILT_MAX), ty.clamp(-TILT_MAX, TILT_MAX))
}

/// Computes the graphics-tablet active rectangle on the phone surface and maps stylus points into
/// normalized `[0, ABS_MAX]` coordinates.
#[derive(Clone, Copy, Debug)]
pub struct GraphicsTabletMapper {
    config: TabletConfig,
    external_width: i32,
    external_height: i32,
}

impl Default for GraphicsTabletMapper {
    fn default() -> Self {
        Self::new()
    }
}

impl GraphicsTabletMapper {
    pub fn new() -> Self {
        Self {
            config: TabletConfig::default(),
            external_width: 1920,
            external_height: 1080,
        }
    }

    pub fn config(&self) -> TabletConfig {
        self.config
    }

    pub fn set_config(&mut self, mut config: TabletConfig) {
        config.area_scale = if config.area_scale.is_finite() {
            config.area_scale.clamp(MIN_AREA_SCALE, MAX_AREA_SCALE)
        } else {
            MAX_AREA_SCALE
        };
        self.config = config;
    }

    pub fn set_external_display_size(&mut self, width: i32, height: i32) {
        if width > 0 && height > 0 {
            self.external_width = width;
            self.external_height = height;
        }
    }

    /// Computes the centered active-area rectangle in surface pixels and physical millimeters.
    pub fn active_area(&self, viewport: &Viewport, companion_mode: bool) -> TabletActiveArea {
        let active = companion_mode && self.config.mode != TabletMode::Off;
        if !active {
            return TabletActiveArea {
                active: false,
                force_proportions: self.config.force_proportions,
                area_scale: self.config.area_scale,
                left_handed: self.config.left_handed,
                ..TabletActiveArea::default()
            };
        }

        let sw = viewport.width.max(1) as f32;
        let sh = viewport.height.max(1) as f32;
        let px_mm_x = viewport.px_per_mm_x();
        let px_mm_y = viewport.px_per_mm_y();
        let sw_mm = sw / px_mm_x;
        let sh_mm = sh / px_mm_y;

        let (base_w_mm, base_h_mm) =
            if self.config.force_proportions && self.external_width > 0 && self.external_height > 0
            {
                let ext_aspect = self.external_width as f32 / self.external_height as f32;
                let surf_aspect = sw_mm / sh_mm;
                if surf_aspect > ext_aspect {
                    (sh_mm * ext_aspect, sh_mm)
                } else {
                    (sw_mm, sw_mm / ext_aspect)
                }
            } else {
                (sw_mm, sh_mm)
            };

        let scale = self.config.area_scale.clamp(MIN_AREA_SCALE, MAX_AREA_SCALE);
        let active_w_mm = (base_w_mm * scale).max(1.0);
        let active_h_mm = (base_h_mm * scale).max(1.0);
        let active_w_px = (active_w_mm * px_mm_x).clamp(1.0, sw);
        let active_h_px = (active_h_mm * px_mm_y).clamp(1.0, sh);
        let left_px = (sw - active_w_px) * 0.5;
        let top_px = (sh - active_h_px) * 0.5;

        TabletActiveArea {
            active: true,
            left_px,
            top_px,
            right_px: left_px + active_w_px,
            bottom_px: top_px + active_h_px,
            width_mm: active_w_mm.round().max(1.0) as i32,
            height_mm: active_h_mm.round().max(1.0) as i32,
            force_proportions: self.config.force_proportions,
            area_scale: scale,
            left_handed: self.config.left_handed,
        }
    }

    /// Maps a surface pixel position `(x, y)` through the active area (and 180° left-handed flip
    /// if enabled) into evdev `[0, ABS_MAX]` coordinates.
    pub fn map_point(
        &self,
        x: f32,
        y: f32,
        viewport: &Viewport,
        companion_mode: bool,
    ) -> (i32, i32) {
        let area = self.active_area(viewport, companion_mode);
        let w = (area.right_px - area.left_px).max(1.0);
        let h = (area.bottom_px - area.top_px).max(1.0);
        let mut u = ((x - area.left_px) / w).clamp(0.0, 1.0);
        let mut v = ((y - area.top_px) / h).clamp(0.0, 1.0);
        if self.config.left_handed {
            u = 1.0 - u;
            v = 1.0 - v;
        }
        (
            (u * ABS_MAX as f32).round().clamp(0.0, ABS_MAX as f32) as i32,
            (v * ABS_MAX as f32).round().clamp(0.0, ABS_MAX as f32) as i32,
        )
    }
}
