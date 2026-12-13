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
    ROSETTA_BLEND_NONE, ROSETTA_COMPOSE_SOLID_COLOR, ROSETTA_TRANSFORM_FLIP_H,
    ROSETTA_TRANSFORM_FLIP_H_ROT_90, ROSETTA_TRANSFORM_FLIP_V, ROSETTA_TRANSFORM_FLIP_V_ROT_90,
    ROSETTA_TRANSFORM_ROT_90, ROSETTA_TRANSFORM_ROT_180, ROSETTA_TRANSFORM_ROT_270,
    RosettaComposeLayer,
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

    #[test]
    fn clip_layer_to_bounds_handles_all_8_transforms_and_offscreen() {
        use crate::bridge::ROSETTA_TRANSFORM_NONE;
        struct ClipCase(u32, f32, f32, [f32; 4]);
        // A 200x100 destination dragged halfway past the left edge: dst=[-100..100, 0..100].
        // Visible dest normalized rect is u in [0.5..1.0], v in [0.0..1.0].
        let cases = [
            ClipCase(
                ROSETTA_TRANSFORM_NONE,
                200.0,
                100.0,
                [100.0, 0.0, 200.0, 100.0],
            ),
            ClipCase(
                ROSETTA_TRANSFORM_FLIP_H,
                200.0,
                100.0,
                [0.0, 0.0, 100.0, 100.0],
            ),
            ClipCase(
                ROSETTA_TRANSFORM_FLIP_V,
                200.0,
                100.0,
                [100.0, 0.0, 200.0, 100.0],
            ),
            ClipCase(
                ROSETTA_TRANSFORM_ROT_180,
                200.0,
                100.0,
                [0.0, 0.0, 100.0, 100.0],
            ),
            ClipCase(
                ROSETTA_TRANSFORM_ROT_90,
                100.0,
                200.0,
                [0.0, 0.0, 100.0, 100.0],
            ),
            ClipCase(
                ROSETTA_TRANSFORM_FLIP_H_ROT_90,
                100.0,
                200.0,
                [0.0, 0.0, 100.0, 100.0],
            ),
            ClipCase(
                ROSETTA_TRANSFORM_FLIP_V_ROT_90,
                100.0,
                200.0,
                [0.0, 100.0, 100.0, 200.0],
            ),
            ClipCase(
                ROSETTA_TRANSFORM_ROT_270,
                100.0,
                200.0,
                [0.0, 100.0, 100.0, 200.0],
            ),
        ];
        for ClipCase(transform, src_w, src_h, expected) in cases {
            let geom = LayerGeometry {
                dst_left: -100,
                dst_top: 0,
                dst_right: 100,
                dst_bottom: 100,
                src_left: 0.0,
                src_top: 0.0,
                src_right: src_w,
                src_bottom: src_h,
                transform,
                is_textured: true,
            };
            let out = clip_layer_to_bounds(geom, 800, 600).expect("partially visible");
            assert_eq!(
                (out.dst_left, out.dst_top, out.dst_right, out.dst_bottom),
                (0, 0, 100, 100)
            );
            let actual = [out.src_left, out.src_top, out.src_right, out.src_bottom];
            for (got, want) in actual.into_iter().zip(expected) {
                assert!(
                    (got - want).abs() < 1e-3,
                    "transform={transform} got={actual:?} want={expected:?}"
                );
            }
        }
        let off = LayerGeometry {
            dst_left: 800,
            dst_top: 0,
            dst_right: 1000,
            dst_bottom: 100,
            src_left: 0.0,
            src_top: 0.0,
            src_right: 200.0,
            src_bottom: 100.0,
            transform: ROSETTA_TRANSFORM_NONE,
            is_textured: true,
        };
        assert!(clip_layer_to_bounds(off, 800, 600).is_none());
    }

    #[test]
    fn cull_occluded_layers_collapses_fullscreen_over_desktop_to_single_layer() {
        use crate::bridge::{
            ADATASPACE_SRGB, HdrStaticMetadata, ROSETTA_BLEND_PREMULTIPLIED,
            ROSETTA_COMPOSE_DEVICE, ROSETTA_TRANSFORM_NONE,
        };
        let make = |cb: u32, l: i32, t: i32, r: i32, b: i32, opaque: bool| RosettaComposeLayer {
            plane_id: cb,
            cb_handle: cb,
            compose_mode: ROSETTA_COMPOSE_DEVICE,
            dst_left: l,
            dst_top: t,
            dst_right: r,
            dst_bottom: b,
            src_left: 0.0,
            src_top: 0.0,
            src_right: (r - l) as f32,
            src_bottom: (b - t) as f32,
            blend_mode: if opaque {
                ROSETTA_BLEND_NONE
            } else {
                ROSETTA_BLEND_PREMULTIPLIED
            },
            alpha: 1.0,
            color_r: 0,
            color_g: 0,
            color_b: 0,
            color_a: 255,
            transform: ROSETTA_TRANSFORM_NONE,
            drm_fourcc: 0,
            dataspace: ADATASPACE_SRGB,
            hdr_metadata: HdrStaticMetadata::default(),
            damage_rect: None,
            flags: 0,
            #[cfg(unix)]
            acquire_fence: None,
        };

        // Wallpaper + top waybar + floating window + fullscreen opaque 3D game above them.
        let layers = vec![
            make(1, 0, 0, 1080, 2400, true),
            make(2, 0, 0, 1080, 64, true),
            make(3, 100, 100, 900, 700, true),
            make(4, 0, 0, 1080, 2400, true),
        ];
        let (kept, covered) = cull_occluded_layers(layers, 1080, 2400);
        assert!(covered);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].cb_handle, 4);

        // Two split opaque panes + top bar together cover the entire screen and cull wallpaper.
        let tiled = vec![
            make(10, 0, 0, 1000, 800, true),     // wallpaper
            make(11, 0, 40, 500, 800, true),     // left pane
            make(12, 500, 40, 1000, 800, true),  // right pane
            make(13, 0, 0, 1000, 40, true),      // top bar
            make(14, 200, 200, 224, 224, false), // translucent cursor on top
        ];
        let (kept_tiled, covered_tiled) = cull_occluded_layers(tiled, 1000, 800);
        assert!(covered_tiled);
        let cbs: Vec<u32> = kept_tiled.iter().map(|l| l.cb_handle).collect();
        assert_eq!(cbs, vec![11, 12, 13, 14]);
    }
}
