//! Normalized display viewport transform (`zoom` in `1.0..=4.0`, top-left `pan_x`/`pan_y`)
//! applied to composed scene layers on the host GPU without touching guest surface dimensions.

pub const MIN_ZOOM: f32 = 1.0;
pub const MAX_ZOOM: f32 = 4.0;
pub const ZOOM_EPSILON: f32 = 1.001;
pub const PAN_EPSILON: f32 = 1e-4;
pub const MAX_PAN_Y: f32 = 0.95;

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
        let raw_z = if zoom.is_finite() {
            zoom.clamp(MIN_ZOOM, MAX_ZOOM)
        } else {
            MIN_ZOOM
        };
        let z = if raw_z <= ZOOM_EPSILON {
            MIN_ZOOM
        } else {
            raw_z
        };
        let max_pan_x = (1.0 - 1.0 / z).max(0.0);
        let raw_px = if pan_x.is_finite() {
            pan_x.clamp(0.0, max_pan_x)
        } else {
            0.0
        };
        let px = if raw_px <= PAN_EPSILON { 0.0 } else { raw_px };
        // Vertical pan is permitted even at 1.0x zoom so the host can lift the desktop above an
        // active Android soft keyboard without resizing guest windows.
        let raw_py = if pan_y.is_finite() {
            pan_y.clamp(0.0, MAX_PAN_Y)
        } else {
            0.0
        };
        let py = if raw_py <= PAN_EPSILON { 0.0 } else { raw_py };
        Self {
            zoom: z,
            pan_x: px,
            pan_y: py,
        }
    }

    pub fn is_identity(self) -> bool {
        self.zoom <= ZOOM_EPSILON && self.pan_x <= PAN_EPSILON && self.pan_y <= PAN_EPSILON
    }
}

use crate::bridge::AslComposeLayer;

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
}

/// Clips `layer` to framebuffer bounds `[0..fb_width, 0..fb_height]` at 1:1 scale,
/// proportionally cropping `src_*`.
/// Returns `None` if the layer is empty or falls completely outside the framebuffer.
pub fn apply_external_crop(
    src: (f32, f32, f32, f32),
    crop: [i32; 4],
    buf_w: i32,
    buf_h: i32,
) -> (f32, f32, f32, f32) {
    let bw = buf_w.max(1);
    let bh = buf_h.max(1);
    let cl = crop[0].clamp(0, bw - 1);
    let ct = crop[1].clamp(0, bh - 1);
    let cr = crop[2].clamp(cl, bw);
    let cb = crop[3].clamp(ct, bh);
    if cr <= cl || cb <= ct {
        return src;
    }
    let (cl_f, ct_f, cr_f, cb_f) = (cl as f32, ct as f32, cr as f32, cb as f32);
    let (sl, st, sr, sb) = src;
    let is_full_buf = sl <= 0.5 && st <= 0.5 && sr >= (bw as f32) - 0.5 && sb >= (bh as f32) - 0.5;
    if is_full_buf {
        return (cl_f, ct_f, cr_f, cb_f);
    }
    let nl = sl.max(cl_f);
    let nt = st.max(ct_f);
    let nr = sr.min(cr_f);
    let nb = sb.min(cb_f);
    if nr > nl && nb > nt {
        (nl, nt, nr, nb)
    } else {
        (cl_f, ct_f, cr_f, cb_f)
    }
}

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
    if viewport.is_identity() {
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
    })
}

fn crop_source_for_subrect(
    layer: &LayerGeometry,
    ix0: f32,
    iy0: f32,
    ix1: f32,
    iy1: f32,
) -> (f32, f32, f32, f32) {
    let dl = layer.dst_left as f32;
    let dt = layer.dst_top as f32;
    let dw = layer.dst_right as f32 - dl;
    let dh = layer.dst_bottom as f32 - dt;
    let u0 = (ix0 - dl) / dw;
    let u1 = (ix1 - dl) / dw;
    let v0 = (iy0 - dt) / dh;
    let v1 = (iy1 - dt) / dh;
    let sw = layer.src_right - layer.src_left;
    let sh = layer.src_bottom - layer.src_top;
    (
        layer.src_left + u0 * sw,
        layer.src_top + v0 * sh,
        layer.src_left + u1 * sw,
        layer.src_top + v1 * sh,
    )
}

/// Projects composition layers through an active zoom/pan viewport, dropping layers outside
/// the visible crop and clearing partial damage hints when zoomed.
pub fn apply_viewport_layers(
    layers: Vec<AslComposeLayer>,
    fb_width: i32,
    fb_height: i32,
    viewport: DisplayViewport,
) -> Vec<AslComposeLayer> {
    if viewport.is_identity() {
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
            out.push(layer);
        }
    }
    out
}

#[cfg(test)]
#[path = "viewport_tests.rs"]
mod tests;
