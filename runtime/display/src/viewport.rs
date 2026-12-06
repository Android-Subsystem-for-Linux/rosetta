//! Normalized display viewport transform (`zoom` in `1.0..=4.0`, top-left `pan_x`/`pan_y`)
//! applied to composed scene layers on the host GPU without touching guest surface dimensions.

pub const MIN_ZOOM: f32 = 1.0;
pub const MAX_ZOOM: f32 = 4.0;
pub const ZOOM_EPSILON: f32 = 1.001;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayViewport {
    pub zoom: f32,
    pub pan_x: f32,
    pub pan_y: f32,
}

impl Default for DisplayViewport {
    fn default() -> Self {
        Self {
            zoom: MIN_ZOOM,
            pan_x: 0.0,
            pan_y: 0.0,
        }
    }
}

impl DisplayViewport {
    pub fn clamped(zoom: f32, pan_x: f32, pan_y: f32) -> Self {
        let z = if zoom.is_finite() {
            zoom.clamp(MIN_ZOOM, MAX_ZOOM)
        } else {
            MIN_ZOOM
        };
        if z <= ZOOM_EPSILON {
            return Self::default();
        }
        let max_pan = (1.0 - 1.0 / z).max(0.0);
        let px = if pan_x.is_finite() {
            pan_x.clamp(0.0, max_pan)
        } else {
            0.0
        };
        let py = if pan_y.is_finite() {
            pan_y.clamp(0.0, max_pan)
        } else {
            0.0
        };
        Self {
            zoom: z,
            pan_x: px,
            pan_y: py,
        }
    }

    pub fn is_zoomed(self) -> bool {
        self.zoom > ZOOM_EPSILON
    }
}

use crate::bridge::{
    ROSETTA_TRANSFORM_FLIP_H, ROSETTA_TRANSFORM_FLIP_H_ROT_90, ROSETTA_TRANSFORM_FLIP_V,
    ROSETTA_TRANSFORM_FLIP_V_ROT_90, ROSETTA_TRANSFORM_ROT_90, ROSETTA_TRANSFORM_ROT_180,
    ROSETTA_TRANSFORM_ROT_270,
};

/// Geometry of a single composition layer in framebuffer pixel coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayerGeometry {
    pub dst_left: i32,
    pub dst_top: i32,
    pub dst_right: i32,
    pub dst_bottom: i32,
    pub src_left: f32,
    pub src_top: f32,
    pub src_right: f32,
    pub src_bottom: f32,
    pub transform: u32,
    pub is_textured: bool,
}

/// Clips `layer` to the active viewport rectangle and remaps it into `[0..fb_w, 0..fb_h]`.
/// Returns `None` if the layer falls completely outside the visible viewport.
pub fn transform_layer(
    layer: LayerGeometry,
    fb_width: i32,
    fb_height: i32,
    viewport: DisplayViewport,
) -> Option<LayerGeometry> {
    if fb_width <= 0 || fb_height <= 0 {
        return None;
    }
    if !viewport.is_zoomed() {
        return Some(layer);
    }

    let fb_w = fb_width as f32;
    let fb_h = fb_height as f32;
    let vx0 = viewport.pan_x * fb_w;
    let vy0 = viewport.pan_y * fb_h;
    let vx1 = (viewport.pan_x + 1.0 / viewport.zoom) * fb_w;
    let vy1 = (viewport.pan_y + 1.0 / viewport.zoom) * fb_h;

    let dl = layer.dst_left as f32;
    let dt = layer.dst_top as f32;
    let dr = layer.dst_right as f32;
    let db = layer.dst_bottom as f32;
    if dr <= dl || db <= dt {
        return None;
    }

    let ix0 = dl.max(vx0);
    let iy0 = dt.max(vy0);
    let ix1 = dr.min(vx1);
    let iy1 = db.min(vy1);
    if ix1 <= ix0 || iy1 <= iy0 {
        return None;
    }

    let (src_left, src_top, src_right, src_bottom) = if layer.is_textured {
        let dw = dr - dl;
        let dh = db - dt;
        let u0 = (ix0 - dl) / dw;
        let u1 = (ix1 - dl) / dw;
        let v0 = (iy0 - dt) / dh;
        let v1 = (iy1 - dt) / dh;
        let (su0, su1, sv0, sv1) = map_dest_uv_to_source(layer.transform, u0, u1, v0, v1);
        let sw = layer.src_right - layer.src_left;
        let sh = layer.src_bottom - layer.src_top;
        (
            layer.src_left + su0 * sw,
            layer.src_top + sv0 * sh,
            layer.src_left + su1 * sw,
            layer.src_top + sv1 * sh,
        )
    } else {
        (
            layer.src_left,
            layer.src_top,
            layer.src_right,
            layer.src_bottom,
        )
    };

    let dst_left = ((ix0 - vx0) * viewport.zoom).round() as i32;
    let dst_top = ((iy0 - vy0) * viewport.zoom).round() as i32;
    let dst_right = ((ix1 - vx0) * viewport.zoom).round() as i32;
    let dst_bottom = ((iy1 - vy0) * viewport.zoom).round() as i32;

    let dst_left = dst_left.clamp(0, fb_width);
    let dst_top = dst_top.clamp(0, fb_height);
    let dst_right = dst_right.clamp(0, fb_width);
    let dst_bottom = dst_bottom.clamp(0, fb_height);
    if dst_right <= dst_left || dst_bottom <= dst_top {
        return None;
    }

    Some(LayerGeometry {
        dst_left,
        dst_top,
        dst_right,
        dst_bottom,
        src_left,
        src_top,
        src_right,
        src_bottom,
        transform: layer.transform,
        is_textured: layer.is_textured,
    })
}

fn map_dest_uv_to_source(
    transform: u32,
    u0: f32,
    u1: f32,
    v0: f32,
    v1: f32,
) -> (f32, f32, f32, f32) {
    match transform {
        ROSETTA_TRANSFORM_FLIP_H => (1.0 - u1, 1.0 - u0, v0, v1),
        ROSETTA_TRANSFORM_FLIP_V => (u0, u1, 1.0 - v1, 1.0 - v0),
        ROSETTA_TRANSFORM_ROT_180 => (1.0 - u1, 1.0 - u0, 1.0 - v1, 1.0 - v0),
        ROSETTA_TRANSFORM_ROT_90 => (v0, v1, 1.0 - u1, 1.0 - u0),
        ROSETTA_TRANSFORM_FLIP_H_ROT_90 => (1.0 - v1, 1.0 - v0, 1.0 - u1, 1.0 - u0),
        ROSETTA_TRANSFORM_FLIP_V_ROT_90 => (v0, v1, u0, u1),
        ROSETTA_TRANSFORM_ROT_270 => (1.0 - v1, 1.0 - v0, u0, u1),
        _ => (u0, u1, v0, v1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamped_viewport_enforces_zoom_and_pan_bounds() {
        assert_eq!(
            DisplayViewport::clamped(0.5, 0.3, 0.3),
            DisplayViewport::default()
        );
        assert_eq!(
            DisplayViewport::clamped(1.0005, 0.2, 0.2),
            DisplayViewport::default()
        );
        let vp = DisplayViewport::clamped(2.0, 0.9, -0.5);
        assert_eq!(vp.zoom, 2.0);
        assert!((vp.pan_x - 0.5).abs() < 1e-6);
        assert_eq!(vp.pan_y, 0.0);
        assert_eq!(DisplayViewport::clamped(9.0, 1.0, 1.0).zoom, MAX_ZOOM);
    }

    #[test]
    fn transform_layer_crops_textured_fullscreen_layer_at_2x_center() {
        let full = LayerGeometry {
            dst_left: 0,
            dst_top: 0,
            dst_right: 1000,
            dst_bottom: 2000,
            src_left: 0.0,
            src_top: 0.0,
            src_right: 1000.0,
            src_bottom: 2000.0,
            transform: 0,
            is_textured: true,
        };
        let vp = DisplayViewport::clamped(2.0, 0.25, 0.25);
        let out = transform_layer(full, 1000, 2000, vp).expect("visible");
        assert_eq!(
            (out.dst_left, out.dst_top, out.dst_right, out.dst_bottom),
            (0, 0, 1000, 2000)
        );
        assert!((out.src_left - 250.0).abs() < 1e-3);
        assert!((out.src_top - 500.0).abs() < 1e-3);
        assert!((out.src_right - 750.0).abs() < 1e-3);
        assert!((out.src_bottom - 1500.0).abs() < 1e-3);
    }

    #[test]
    fn transform_layer_culls_offscreen_and_keeps_adjacent_tiles_seamless() {
        let vp = DisplayViewport::clamped(2.0, 0.25, 0.0);
        let offscreen = LayerGeometry {
            dst_left: 0,
            dst_top: 0,
            dst_right: 200,
            dst_bottom: 200,
            src_left: 0.0,
            src_top: 0.0,
            src_right: 200.0,
            src_bottom: 200.0,
            transform: 0,
            is_textured: true,
        };
        assert!(transform_layer(offscreen, 1000, 1000, vp).is_none());

        let left_tile = LayerGeometry {
            dst_left: 200,
            dst_top: 0,
            dst_right: 500,
            dst_bottom: 500,
            src_left: 0.0,
            src_top: 0.0,
            src_right: 300.0,
            src_bottom: 500.0,
            transform: 0,
            is_textured: true,
        };
        let right_tile = LayerGeometry {
            dst_left: 500,
            dst_top: 0,
            dst_right: 800,
            dst_bottom: 500,
            src_left: 0.0,
            src_top: 0.0,
            src_right: 300.0,
            src_bottom: 500.0,
            transform: 0,
            is_textured: true,
        };
        let l = transform_layer(left_tile, 1000, 1000, vp).expect("left");
        let r = transform_layer(right_tile, 1000, 1000, vp).expect("right");
        assert_eq!(l.dst_left, 0);
        assert_eq!(l.dst_right, r.dst_left);
        assert_eq!(r.dst_right, 1000);
        assert!((l.src_left - 50.0).abs() < 1e-3);
        assert!((r.src_right - 250.0).abs() < 1e-3);
    }
}
