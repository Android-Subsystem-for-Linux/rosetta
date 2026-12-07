//! Pointer cursor layer emission (client cursor surface or lazily-cached 24x24 arrow sprite).

use smithay::input::pointer::{CursorImageStatus, CursorImageSurfaceData};
use smithay::wayland::compositor::with_states;

use crate::bridge::{
    ADATASPACE_SRGB, HdrStaticMetadata, ROSETTA_BLEND_PREMULTIPLIED, ROSETTA_COMPOSE_DEVICE,
    ROSETTA_TRANSFORM_NONE, RosettaComposeLayer, ShmSource,
};
use crate::pixel::{DRM_FORMAT_ABGR8888, PixelRect};

use super::scene::collect_surface_tree;
use super::state::CompositorState;

const DEFAULT_CURSOR_SIZE: i32 = 24;

pub(super) fn append_cursor_layer(
    state: &mut CompositorState,
    scale: f32,
    layers: &mut Vec<RosettaComposeLayer>,
) {
    if !state.seat.pointer_visible || state.seat.is_pointer_locked() {
        return;
    }
    let px = state.seat.pointer_x.round() as i32;
    let py = state.seat.pointer_y.round() as i32;
    match state.seat.cursor_status.clone() {
        CursorImageStatus::Hidden => {}
        CursorImageStatus::Surface(surf) => {
            let hotspot = with_states(&surf, |states| {
                states
                    .data_map
                    .get::<CursorImageSurfaceData>()
                    .map(|m| m.lock().unwrap().hotspot)
                    .unwrap_or_default()
            });
            collect_surface_tree(&surf, px - hotspot.x, py - hotspot.y, scale, layers);
        }
        CursorImageStatus::Named(_) => {
            let Some(cb) = ensure_default_cursor_cb(state) else {
                return;
            };
            let dl = (px as f32 * scale).round() as i32;
            let dt = (py as f32 * scale).round() as i32;
            let size_px = (DEFAULT_CURSOR_SIZE as f32 * scale).round().max(12.0) as i32;
            layers.push(RosettaComposeLayer {
                cb_handle: cb,
                compose_mode: ROSETTA_COMPOSE_DEVICE,
                dst_left: dl,
                dst_top: dt,
                dst_right: dl + size_px,
                dst_bottom: dt + size_px,
                src_left: 0.0,
                src_top: 0.0,
                src_right: DEFAULT_CURSOR_SIZE as f32,
                src_bottom: DEFAULT_CURSOR_SIZE as f32,
                blend_mode: ROSETTA_BLEND_PREMULTIPLIED,
                alpha: 1.0,
                color_r: 0,
                color_g: 0,
                color_b: 0,
                color_a: 255,
                transform: ROSETTA_TRANSFORM_NONE,
                drm_fourcc: DRM_FORMAT_ABGR8888,
                dataspace: ADATASPACE_SRGB,
                hdr_metadata: HdrStaticMetadata::default(),
                damage_rect: None,
                flags: 0,
                acquire_fence: None,
            });
        }
    }
}

fn ensure_default_cursor_cb(state: &mut CompositorState) -> Option<u32> {
    if let Some(cb) = state.default_cursor_cb {
        return Some(cb);
    }
    let cb = state.backend.create_2d_buffer(
        DEFAULT_CURSOR_SIZE,
        DEFAULT_CURSOR_SIZE,
        DRM_FORMAT_ABGR8888,
    )?;
    let pixels = render_arrow_cursor_rgba8();
    let rect = PixelRect {
        x: 0,
        y: 0,
        width: DEFAULT_CURSOR_SIZE as usize,
        height: DEFAULT_CURSOR_SIZE as usize,
    };
    if state
        .backend
        .upload_2d_buffer(
            cb,
            rect,
            ShmSource::Slice {
                data: &pixels,
                src_stride: (DEFAULT_CURSOR_SIZE as usize) * 4,
            },
        )
        .is_err()
    {
        state.backend.close_color_buffer(cb);
        return None;
    }
    state.default_cursor_cb = Some(cb);
    Some(cb)
}

fn arrow_body_pixel(x: usize, y: usize) -> bool {
    (y <= 18 && x <= y && (y < 14 || x <= (18 - y) * 2))
        || ((14..22).contains(&y) && (4..9).contains(&x) && x + 8 >= y && x + 5 <= y)
}

/// Renders a crisp 24x24 premultiplied RGBA8 arrow pointer with a 1px black outline.
fn render_arrow_cursor_rgba8() -> Vec<u8> {
    const N: usize = DEFAULT_CURSOR_SIZE as usize;
    let mut pixels = vec![0u8; N * N * 4];
    for y in 0..N {
        for x in 0..N {
            let in_body = arrow_body_pixel(x, y);
            let is_outline = !in_body
                && [
                    (x.wrapping_sub(1), y),
                    (x + 1, y),
                    (x, y.wrapping_sub(1)),
                    (x, y + 1),
                ]
                .iter()
                .any(|&(nx, ny)| nx < N && ny < N && arrow_body_pixel(nx, ny));
            let idx = (y * N + x) * 4;
            if in_body {
                pixels[idx..idx + 4].copy_from_slice(&[255, 255, 255, 255]);
            } else if is_outline {
                pixels[idx..idx + 4].copy_from_slice(&[0, 0, 0, 255]);
            }
        }
    }
    pixels
}
