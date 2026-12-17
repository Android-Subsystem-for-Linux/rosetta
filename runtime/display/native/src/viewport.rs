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
    ROSETTA_BLEND_NONE, ROSETTA_COMPOSE_DEVICE, ROSETTA_COMPOSE_SOLID_COLOR,
    ROSETTA_LAYER_FLAG_DIRECT_SCANOUT, ROSETTA_TRANSFORM_FLIP_H, ROSETTA_TRANSFORM_FLIP_H_ROT_90,
    ROSETTA_TRANSFORM_FLIP_V, ROSETTA_TRANSFORM_FLIP_V_ROT_90, ROSETTA_TRANSFORM_ROT_90,
    ROSETTA_TRANSFORM_ROT_180, ROSETTA_TRANSFORM_ROT_270, RosettaComposeLayer,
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

/// Clips `layer` to framebuffer bounds `[0..fb_width, 0..fb_height]` at 1:1 scale,
/// proportionally cropping `src_*` across all 8 `ROSETTA_TRANSFORM_*` orientations.
/// Returns `None` if the layer is empty or falls completely outside the framebuffer.
pub fn clip_layer_to_bounds(
    layer: LayerGeometry,
    fb_width: i32,
    fb_height: i32,
) -> Option<LayerGeometry> {
    if fb_width <= 0 || fb_height <= 0 {
        return None;
    }
    if layer.dst_right <= layer.dst_left || layer.dst_bottom <= layer.dst_top {
        return None;
    }
    let ix0 = layer.dst_left.max(0);
    let iy0 = layer.dst_top.max(0);
    let ix1 = layer.dst_right.min(fb_width);
    let iy1 = layer.dst_bottom.min(fb_height);
    if ix1 <= ix0 || iy1 <= iy0 {
        return None;
    }
    if ix0 == layer.dst_left
        && iy0 == layer.dst_top
        && ix1 == layer.dst_right
        && iy1 == layer.dst_bottom
    {
        return Some(layer);
    }

    let (src_left, src_top, src_right, src_bottom) =
        crop_source_for_subrect(&layer, ix0 as f32, iy0 as f32, ix1 as f32, iy1 as f32);
    Some(LayerGeometry {
        dst_left: ix0,
        dst_top: iy0,
        dst_right: ix1,
        dst_bottom: iy1,
        src_left,
        src_top,
        src_right,
        src_bottom,
        transform: layer.transform,
        is_textured: layer.is_textured,
    })
}

/// Clips `layer` to the active viewport rectangle and remaps it into `[0..fb_w, 0..fb_h]`.
/// Returns `None` if the layer falls completely outside the visible viewport.
pub fn transform_layer(
    layer: LayerGeometry,
    fb_width: i32,
    fb_height: i32,
    viewport: DisplayViewport,
) -> Option<LayerGeometry> {
    if !viewport.is_zoomed() {
        return clip_layer_to_bounds(layer, fb_width, fb_height);
    }
    if fb_width <= 0 || fb_height <= 0 {
        return None;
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

    let (src_left, src_top, src_right, src_bottom) =
        crop_source_for_subrect(&layer, ix0, iy0, ix1, iy1);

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

fn crop_source_for_subrect(
    layer: &LayerGeometry,
    ix0: f32,
    iy0: f32,
    ix1: f32,
    iy1: f32,
) -> (f32, f32, f32, f32) {
    if !layer.is_textured {
        return (
            layer.src_left,
            layer.src_top,
            layer.src_right,
            layer.src_bottom,
        );
    }
    let dl = layer.dst_left as f32;
    let dt = layer.dst_top as f32;
    let dw = layer.dst_right as f32 - dl;
    let dh = layer.dst_bottom as f32 - dt;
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
}

pub(crate) fn map_dest_uv_to_source(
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScreenRect {
    l: i32,
    t: i32,
    r: i32,
    b: i32,
}

impl ScreenRect {
    fn clipped(l: i32, t: i32, r: i32, b: i32, fb_w: i32, fb_h: i32) -> Option<Self> {
        let cl = l.max(0);
        let ct = t.max(0);
        let cr = r.min(fb_w);
        let cb = b.min(fb_h);
        (cr > cl && cb > ct).then_some(Self {
            l: cl,
            t: ct,
            r: cr,
            b: cb,
        })
    }

    fn intersects(self, o: Self) -> bool {
        self.l < o.r && self.r > o.l && self.t < o.b && self.b > o.t
    }
}

fn is_layer_opaque(layer: &RosettaComposeLayer) -> bool {
    if layer.blend_mode != ROSETTA_BLEND_NONE || layer.alpha < 0.999 {
        return false;
    }
    if layer.compose_mode == ROSETTA_COMPOSE_SOLID_COLOR && layer.color_a < 255 {
        return false;
    }
    true
}

fn is_rect_covered(target: ScreenRect, occluders: &[ScreenRect]) -> bool {
    let mut uncovered = Vec::with_capacity(8);
    uncovered.push(target);
    let mut next = Vec::with_capacity(8);
    for &occ in occluders {
        next.clear();
        for rect in &uncovered {
            if !rect.intersects(occ) {
                next.push(*rect);
                continue;
            }
            if rect.t < occ.t {
                next.push(ScreenRect {
                    l: rect.l,
                    t: rect.t,
                    r: rect.r,
                    b: occ.t,
                });
            }
            if rect.b > occ.b {
                next.push(ScreenRect {
                    l: rect.l,
                    t: occ.b,
                    r: rect.r,
                    b: rect.b,
                });
            }
            let mid_t = rect.t.max(occ.t);
            let mid_b = rect.b.min(occ.b);
            if rect.l < occ.l {
                next.push(ScreenRect {
                    l: rect.l,
                    t: mid_t,
                    r: occ.l,
                    b: mid_b,
                });
            }
            if rect.r > occ.r {
                next.push(ScreenRect {
                    l: occ.r,
                    t: mid_t,
                    r: rect.r,
                    b: mid_b,
                });
            }
        }
        if next.is_empty() {
            return true;
        }
        if next.len() > 32 {
            // Conservative cap avoids fragment explosion on complex overlapping layouts.
            return false;
        }
        std::mem::swap(&mut uncovered, &mut next);
    }
    uncovered.is_empty()
}

/// Top-down offscreen and exact opaque-rectangle occlusion culling on a bottom-to-top layer stack.
/// Returns `(surviving_layers, screen_fully_covered_opaquely)`.
pub fn cull_occluded_layers(
    layers: Vec<RosettaComposeLayer>,
    fb_width: i32,
    fb_height: i32,
) -> (Vec<RosettaComposeLayer>, bool) {
    if fb_width <= 0 || fb_height <= 0 || layers.is_empty() {
        return (Vec::new(), false);
    }
    let mut occluders: Vec<ScreenRect> = Vec::with_capacity(layers.len());
    let mut kept_rev: Vec<RosettaComposeLayer> = Vec::with_capacity(layers.len());
    for layer in layers.into_iter().rev() {
        let Some(vis) = ScreenRect::clipped(
            layer.dst_left,
            layer.dst_top,
            layer.dst_right,
            layer.dst_bottom,
            fb_width,
            fb_height,
        ) else {
            continue;
        };
        if is_rect_covered(vis, &occluders) {
            continue;
        }
        if is_layer_opaque(&layer) {
            occluders.push(vis);
        }
        kept_rev.push(layer);
    }
    kept_rev.reverse();
    let full = ScreenRect {
        l: 0,
        t: 0,
        r: fb_width,
        b: fb_height,
    };
    let screen_covered = is_rect_covered(full, &occluders);
    (kept_rev, screen_covered)
}

/// Projects composition layers through an active zoom/pan viewport, dropping layers outside
/// the visible crop and clearing partial damage / direct-scanout hints when zoomed.
pub fn apply_viewport_layers(
    layers: Vec<RosettaComposeLayer>,
    fb_width: i32,
    fb_height: i32,
    viewport: DisplayViewport,
) -> Vec<RosettaComposeLayer> {
    if !viewport.is_zoomed() {
        return layers;
    }
    let mut out = Vec::with_capacity(layers.len());
    for mut layer in layers {
        let geom = LayerGeometry {
            dst_left: layer.dst_left,
            dst_top: layer.dst_top,
            dst_right: layer.dst_right,
            dst_bottom: layer.dst_bottom,
            src_left: layer.src_left,
            src_top: layer.src_top,
            src_right: layer.src_right,
            src_bottom: layer.src_bottom,
            transform: layer.transform,
            is_textured: layer.compose_mode == ROSETTA_COMPOSE_DEVICE,
        };
        if let Some(mapped) = transform_layer(geom, fb_width, fb_height, viewport) {
            layer.dst_left = mapped.dst_left;
            layer.dst_top = mapped.dst_top;
            layer.dst_right = mapped.dst_right;
            layer.dst_bottom = mapped.dst_bottom;
            layer.src_left = mapped.src_left;
            layer.src_top = mapped.src_top;
            layer.src_right = mapped.src_right;
            layer.src_bottom = mapped.src_bottom;
            layer.damage_rect = None;
            layer.flags &= !ROSETTA_LAYER_FLAG_DIRECT_SCANOUT;
            out.push(layer);
        }
    }
    out
}

#[cfg(test)]
#[path = "viewport_tests.rs"]
mod tests;
