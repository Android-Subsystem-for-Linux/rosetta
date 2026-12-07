//! Window-stack scene builder producing `Vec<RosettaComposeLayer>` for single-pass
//! hardware composition (`CompositorGl`) and Direct Scanout (`fb->post()`).

use std::collections::HashSet;
use std::os::fd::{AsRawFd, OwnedFd};

use wayland_protocols_wlr::layer_shell::v1::server::zwlr_layer_shell_v1::Layer;
use wayland_server::protocol::wl_output::Transform;

use crate::bridge::{
    ADATASPACE_SRGB, HdrStaticMetadata, ROSETTA_BLEND_NONE, ROSETTA_BLEND_PREMULTIPLIED,
    ROSETTA_COMPOSE_DEVICE, ROSETTA_COMPOSE_SOLID_COLOR, ROSETTA_LAYER_FLAG_ALLOW_TEARING,
    ROSETTA_LAYER_FLAG_DIRECT_SCANOUT, ROSETTA_TRANSFORM_FLIP_H, ROSETTA_TRANSFORM_FLIP_H_ROT_90,
    ROSETTA_TRANSFORM_FLIP_V, ROSETTA_TRANSFORM_FLIP_V_ROT_90, ROSETTA_TRANSFORM_NONE,
    ROSETTA_TRANSFORM_ROT_90, ROSETTA_TRANSFORM_ROT_180, ROSETTA_TRANSFORM_ROT_270,
    RosettaComposeLayer, ShmSource,
};
use crate::pixel::{DRM_FORMAT_ABGR8888, PixelRect, is_opaque_fourcc};

use super::seat::CursorMode;
use super::shell::{layer_surface_rect, surface_origin, toplevel_origin};
use super::state::CompositorState;
use super::surface::{SurfaceContent, SurfaceId};

const DEFAULT_CURSOR_SIZE: i32 = 24;

/// Built composition scene together with all `cb_handle`s referenced by device layers.
pub struct BuiltScene {
    pub layers: Vec<RosettaComposeLayer>,
    pub referenced_cbs: HashSet<u32>,
}

/// Walks the window stack bottom-to-top and constructs hardware composition layers.
pub fn build_scene(state: &mut CompositorState) -> BuiltScene {
    let phys_w = state.output.config.width as i32;
    let phys_h = state.output.config.height as i32;
    let scale = state.output.config.scale;
    let mut layers = Vec::with_capacity(8);
    let mut referenced_cbs = HashSet::new();

    collect_layer_surfaces(
        state,
        Layer::Background,
        scale,
        &mut layers,
        &mut referenced_cbs,
    );
    collect_layer_surfaces(
        state,
        Layer::Bottom,
        scale,
        &mut layers,
        &mut referenced_cbs,
    );

    let toplevels = state.shell.toplevel_order.clone();
    for tid in toplevels {
        let Some(tl) = state.shell.toplevels.get(&tid) else {
            continue;
        };
        if !tl.mapped {
            continue;
        }
        let sid = tl.surface_id;
        let (ox, oy) = toplevel_origin(state, tid);
        collect_surface_tree(state, sid, ox, oy, scale, &mut layers, &mut referenced_cbs);
    }

    let popups = state.shell.popup_order.clone();
    for pid in popups {
        if let Some(p) = state.shell.popups.get(&pid) {
            let sid = p.surface_id;
            let (ox, oy) = surface_origin(state, sid);
            collect_surface_tree(state, sid, ox, oy, scale, &mut layers, &mut referenced_cbs);
        }
    }

    collect_layer_surfaces(state, Layer::Top, scale, &mut layers, &mut referenced_cbs);
    collect_layer_surfaces(
        state,
        Layer::Overlay,
        scale,
        &mut layers,
        &mut referenced_cbs,
    );

    // Emit drag-and-drop icon surface (if dragging) and software cursor above windows.
    if let Some(icon_sid) = super::dnd::drag_icon_surface(state) {
        let px = state.seat.pointer_x.round() as i32;
        let py = state.seat.pointer_y.round() as i32;
        collect_surface_tree(
            state,
            icon_sid,
            px,
            py,
            scale,
            &mut layers,
            &mut referenced_cbs,
        );
    }
    append_cursor_layer(state, scale, &mut layers, &mut referenced_cbs);

    // Prepend black solid background unless the bottom layer already covers the full screen opaquely.
    let covered_opaquely = layers.first().is_some_and(|l| {
        l.blend_mode == ROSETTA_BLEND_NONE
            && l.dst_left <= 0
            && l.dst_top <= 0
            && l.dst_right >= phys_w
            && l.dst_bottom >= phys_h
    });
    if !covered_opaquely {
        layers.insert(0, solid_black_layer(phys_w, phys_h));
    }

    // Mark single fullscreen opaque uncropped unrotated device layer for Direct Scanout.
    if layers.len() == 1 {
        let l = &mut layers[0];
        if l.compose_mode == ROSETTA_COMPOSE_DEVICE
            && l.blend_mode == ROSETTA_BLEND_NONE
            && l.transform == ROSETTA_TRANSFORM_NONE
            && l.dst_left == 0
            && l.dst_top == 0
            && l.dst_right == phys_w
            && l.dst_bottom == phys_h
            && l.src_left == 0.0
            && l.src_top == 0.0
            && (l.src_right - phys_w as f32).abs() < 0.5
            && (l.src_bottom - phys_h as f32).abs() < 0.5
        {
            l.flags |= ROSETTA_LAYER_FLAG_DIRECT_SCANOUT;
        }
    }

    BuiltScene {
        layers,
        referenced_cbs,
    }
}

fn collect_layer_surfaces(
    state: &mut CompositorState,
    layer: Layer,
    scale: f32,
    layers: &mut Vec<RosettaComposeLayer>,
    referenced_cbs: &mut HashSet<u32>,
) {
    let ids = state.shell.layer_order.clone();
    for lid in ids {
        let surface_id = match state.shell.layer_surfaces.get(&lid) {
            Some(ls) if ls.layer == layer => ls.surface_id,
            _ => continue,
        };
        let r = layer_surface_rect(state, lid);
        collect_surface_tree(state, surface_id, r.x, r.y, scale, layers, referenced_cbs);
    }
}

fn collect_surface_tree(
    state: &mut CompositorState,
    sid: SurfaceId,
    ox: i32,
    oy: i32,
    scale: f32,
    layers: &mut Vec<RosettaComposeLayer>,
    referenced_cbs: &mut HashSet<u32>,
) {
    let Some((below, above)) = state
        .surfaces
        .get(&sid)
        .map(|s| (s.subsurfaces_below.clone(), s.subsurfaces_above.clone()))
    else {
        return;
    };
    for sub_id in below {
        if let Some((sub_sid, sx, sy)) = state
            .subsurfaces
            .get(&sub_id)
            .map(|sub| (sub.surface_id, sub.x, sub.y))
        {
            collect_surface_tree(
                state,
                sub_sid,
                ox + sx,
                oy + sy,
                scale,
                layers,
                referenced_cbs,
            );
        }
    }
    if let Some(layer) = surface_to_layer(state, sid, ox, oy, scale) {
        if layer.compose_mode == ROSETTA_COMPOSE_DEVICE && layer.cb_handle != 0 {
            referenced_cbs.insert(layer.cb_handle);
        }
        layers.push(layer);
    }
    for sub_id in above {
        if let Some((sub_sid, sx, sy)) = state
            .subsurfaces
            .get(&sub_id)
            .map(|sub| (sub.surface_id, sub.x, sub.y))
        {
            collect_surface_tree(
                state,
                sub_sid,
                ox + sx,
                oy + sy,
                scale,
                layers,
                referenced_cbs,
            );
        }
    }
}

fn surface_to_layer(
    state: &mut CompositorState,
    sid: SurfaceId,
    ox: i32,
    oy: i32,
    scale: f32,
) -> Option<RosettaComposeLayer> {
    let surf = state.surfaces.get_mut(&sid)?;
    let (lw, lh) = surf.logical_size()?;
    let dst_left = (ox as f32 * scale).round() as i32;
    let dst_top = (oy as f32 * scale).round() as i32;
    let dst_right = ((ox + lw) as f32 * scale).round() as i32;
    let dst_bottom = ((oy + lh) as f32 * scale).round() as i32;
    if dst_right <= dst_left || dst_bottom <= dst_top {
        return None;
    }

    let opaque_surface = surf.opaque_covers_surface();
    let viewport_src = surf.current.viewport_src;
    let buffer_scale = surf.current.buffer_scale.max(1);
    let buffer_transform = surf.current.buffer_transform;
    let dataspace = surf.current.dataspace;
    let hdr_metadata = surf.current.hdr_metadata;
    let damage_rect = if surf.current.needs_full_present_damage {
        surf.current.needs_full_present_damage = false;
        surf.current.pending_present_damage = None;
        None
    } else {
        surf.current.pending_present_damage.take()
    };
    let tearing_flag = if surf.current.allow_tearing {
        ROSETTA_LAYER_FLAG_ALLOW_TEARING
    } else {
        0
    };

    match &mut surf.current.content {
        SurfaceContent::None => None,
        SurfaceContent::SolidColor { r, g, b, a } => Some(RosettaComposeLayer {
            cb_handle: 0,
            compose_mode: ROSETTA_COMPOSE_SOLID_COLOR,
            dst_left,
            dst_top,
            dst_right,
            dst_bottom,
            src_left: 0.0,
            src_top: 0.0,
            src_right: 0.0,
            src_bottom: 0.0,
            blend_mode: if *a == 255 {
                ROSETTA_BLEND_NONE
            } else {
                ROSETTA_BLEND_PREMULTIPLIED
            },
            // Keep alpha = 1.0: `color_a` already carries the alpha channel for solid fills.
            alpha: 1.0,
            color_r: *r,
            color_g: *g,
            color_b: *b,
            color_a: *a,
            transform: ROSETTA_TRANSFORM_NONE,
            drm_fourcc: 0,
            dataspace: ADATASPACE_SRGB,
            hdr_metadata: HdrStaticMetadata::default(),
            damage_rect: None,
            flags: 0,
            acquire_fence: None,
        }),
        SurfaceContent::Texture {
            cb_handle,
            buf_width,
            buf_height,
            drm_fourcc,
            y_invert,
            acquire_fence,
        } => {
            let fence_for_layer = clone_unsignaled_fence(acquire_fence);
            let (src_left, src_top, src_right, src_bottom) =
                if let Some((sx, sy, sw, sh)) = viewport_src {
                    let bs = buffer_scale as f64;
                    (
                        (sx * bs) as f32,
                        (sy * bs) as f32,
                        ((sx + sw) * bs) as f32,
                        ((sy + sh) * bs) as f32,
                    )
                } else {
                    (0.0, 0.0, *buf_width as f32, *buf_height as f32)
                };
            let opaque = is_opaque_fourcc(*drm_fourcc) || opaque_surface;
            Some(RosettaComposeLayer {
                cb_handle: *cb_handle,
                compose_mode: ROSETTA_COMPOSE_DEVICE,
                dst_left,
                dst_top,
                dst_right,
                dst_bottom,
                src_left,
                src_top,
                src_right,
                src_bottom,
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
                transform: map_transform(buffer_transform, *y_invert),
                drm_fourcc: *drm_fourcc,
                dataspace,
                hdr_metadata,
                damage_rect,
                flags: tearing_flag,
                acquire_fence: fence_for_layer,
            })
        }
    }
}

fn clone_unsignaled_fence(slot: &mut Option<OwnedFd>) -> Option<OwnedFd> {
    let fd = slot.as_ref()?;
    let mut pfd = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: Non-blocking `poll(timeout=0)` on a valid live `sync_file` FD.
    let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
    if rc > 0 && (pfd.revents & (libc::POLLIN | libc::POLLERR | libc::POLLNVAL)) != 0 {
        *slot = None;
        return None;
    }
    fd.try_clone().ok()
}

fn append_cursor_layer(
    state: &mut CompositorState,
    scale: f32,
    layers: &mut Vec<RosettaComposeLayer>,
    referenced_cbs: &mut HashSet<u32>,
) {
    if !state.seat.pointer_visible || state.seat.is_pointer_locked() {
        return;
    }
    let px = state.seat.pointer_x.round() as i32;
    let py = state.seat.pointer_y.round() as i32;
    match state.seat.cursor_mode {
        CursorMode::Hidden => {}
        CursorMode::Surface {
            surface_id,
            hotspot_x,
            hotspot_y,
        } => {
            collect_surface_tree(
                state,
                surface_id,
                px - hotspot_x,
                py - hotspot_y,
                scale,
                layers,
                referenced_cbs,
            );
        }
        CursorMode::DefaultArrow => {
            let Some(cb) = ensure_default_cursor_cb(state) else {
                return;
            };
            let dl = (px as f32 * scale).round() as i32;
            let dt = (py as f32 * scale).round() as i32;
            let size_px = (DEFAULT_CURSOR_SIZE as f32 * scale).round().max(12.0) as i32;
            referenced_cbs.insert(cb);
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

/// Renders a crisp 24x24 premultiplied RGBA8 arrow pointer with a 1px black outline.
fn render_arrow_cursor_rgba8() -> Vec<u8> {
    const N: usize = DEFAULT_CURSOR_SIZE as usize;
    let mut pixels = vec![0u8; N * N * 4];
    for y in 0..N {
        for x in 0..N {
            let in_body = (y <= 18 && x <= y && (y < 14 || x <= (18 - y) * 2))
                || ((14..22).contains(&y) && (4..9).contains(&x) && x + 8 >= y && x + 5 <= y);
            let is_outline = if !in_body {
                let neighbors = [
                    (x.wrapping_sub(1), y),
                    (x + 1, y),
                    (x, y.wrapping_sub(1)),
                    (x, y + 1),
                ];
                neighbors.iter().any(|&(nx, ny)| {
                    nx < N
                        && ny < N
                        && ((ny <= 18 && nx <= ny && (ny < 14 || nx <= (18 - ny) * 2))
                            || ((14..22).contains(&ny)
                                && (4..9).contains(&nx)
                                && nx + 8 >= ny
                                && nx + 5 <= ny))
                })
            } else {
                false
            };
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

fn solid_black_layer(width: i32, height: i32) -> RosettaComposeLayer {
    RosettaComposeLayer {
        cb_handle: 0,
        compose_mode: ROSETTA_COMPOSE_SOLID_COLOR,
        dst_left: 0,
        dst_top: 0,
        dst_right: width,
        dst_bottom: height,
        src_left: 0.0,
        src_top: 0.0,
        src_right: 0.0,
        src_bottom: 0.0,
        blend_mode: ROSETTA_BLEND_NONE,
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
        acquire_fence: None,
    }
}

fn map_transform(transform: Transform, y_invert: bool) -> u32 {
    let base = match transform {
        Transform::Normal => ROSETTA_TRANSFORM_NONE,
        Transform::_90 => ROSETTA_TRANSFORM_ROT_90,
        Transform::_180 => ROSETTA_TRANSFORM_ROT_180,
        Transform::_270 => ROSETTA_TRANSFORM_ROT_270,
        Transform::Flipped => ROSETTA_TRANSFORM_FLIP_H,
        Transform::Flipped90 => ROSETTA_TRANSFORM_FLIP_H_ROT_90,
        Transform::Flipped180 => ROSETTA_TRANSFORM_FLIP_V,
        Transform::Flipped270 => ROSETTA_TRANSFORM_FLIP_V_ROT_90,
        _ => ROSETTA_TRANSFORM_NONE,
    };
    if !y_invert {
        return base;
    }
    // Compose vertical flip (bit 1 in HWC2 transform representation for non-rotated cases).
    match base {
        ROSETTA_TRANSFORM_NONE => ROSETTA_TRANSFORM_FLIP_V,
        ROSETTA_TRANSFORM_FLIP_V => ROSETTA_TRANSFORM_NONE,
        ROSETTA_TRANSFORM_FLIP_H => ROSETTA_TRANSFORM_ROT_180,
        ROSETTA_TRANSFORM_ROT_180 => ROSETTA_TRANSFORM_FLIP_H,
        ROSETTA_TRANSFORM_ROT_90 => ROSETTA_TRANSFORM_FLIP_V_ROT_90,
        ROSETTA_TRANSFORM_FLIP_V_ROT_90 => ROSETTA_TRANSFORM_ROT_90,
        ROSETTA_TRANSFORM_ROT_270 => ROSETTA_TRANSFORM_FLIP_H_ROT_90,
        ROSETTA_TRANSFORM_FLIP_H_ROT_90 => ROSETTA_TRANSFORM_ROT_270,
        other => other,
    }
}
