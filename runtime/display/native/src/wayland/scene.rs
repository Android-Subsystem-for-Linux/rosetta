//! Window-stack scene builder producing `Vec<RosettaComposeLayer>` for Tier 1
//! `ASurfaceControl` hardware overlay composition and Direct Scanout.

use std::collections::HashSet;
use std::os::fd::{AsRawFd, OwnedFd};

use smithay::wayland::compositor::{
    SubsurfaceCachedState, SurfaceAttributes, SurfaceData, TraversalAction, get_parent,
    with_surface_tree_upward,
};
use smithay::wayland::shell::wlr_layer::Layer;
use smithay::wayland::viewporter::ViewportCachedState;
use wayland_server::protocol::{wl_output::Transform, wl_surface::WlSurface};

use crate::bridge::{
    ADATASPACE_SRGB, HdrStaticMetadata, ROSETTA_BLEND_NONE, ROSETTA_BLEND_PREMULTIPLIED,
    ROSETTA_COMPOSE_DEVICE, ROSETTA_COMPOSE_SOLID_COLOR, ROSETTA_LAYER_FLAG_ALLOW_TEARING,
    ROSETTA_LAYER_FLAG_DIRECT_SCANOUT, ROSETTA_TRANSFORM_FLIP_H, ROSETTA_TRANSFORM_FLIP_H_ROT_90,
    ROSETTA_TRANSFORM_FLIP_V, ROSETTA_TRANSFORM_FLIP_V_ROT_90, ROSETTA_TRANSFORM_NONE,
    ROSETTA_TRANSFORM_ROT_90, ROSETTA_TRANSFORM_ROT_180, ROSETTA_TRANSFORM_ROT_270,
    RosettaComposeLayer,
};
use crate::pixel::{PixelRect, is_opaque_fourcc};
use crate::viewport::cull_occluded_layers;

use super::color_management::ColorSurfaceCachedState;
use super::cursor::append_cursor_layer;
use super::layout::{layer_surface_rect, surface_origin, toplevel_surface_origin};
use super::shell::{PopupId, ShellSurfaceTag, ToplevelId, shell_tag};
use super::state::CompositorState;
use super::surface_state::{
    SurfaceContent, surface_logical_size_from_data, surface_opaque_covers_all,
    with_render_state_from_data,
};
use super::tearing::TearingCachedState;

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

    let active_fs = active_fullscreen_toplevel(state);
    let popups = state.shell.popup_order.clone();
    if let Some(fs_tid) = active_fs {
        // Per xdg_toplevel.set_fullscreen, a fullscreen toplevel owns the entire output over
        // an opaque black backdrop. `cull_occluded_layers` drops this backdrop when `fs_tid`
        // is opaque (1-layer DIRECT_SCANOUT), while alpha-format fullscreen apps stay on 2 HWC
        // overlay layers without GLES fallback.
        layers.push(solid_black_layer(phys_w, phys_h));
        collect_toplevel_window(state, fs_tid, scale, &mut layers);
        for &pid in &popups {
            if popup_belongs_to_toplevel(state, pid, fs_tid) {
                collect_popup_window(state, pid, scale, &mut layers);
            }
        }
    } else {
        collect_layer_surfaces(state, Layer::Background, scale, &mut layers);
        collect_layer_surfaces(state, Layer::Bottom, scale, &mut layers);

        let toplevels = state.shell.toplevel_order.clone();
        for tid in toplevels {
            collect_toplevel_window(state, tid, scale, &mut layers);
        }
        for &pid in &popups {
            collect_popup_window(state, pid, scale, &mut layers);
        }

        collect_layer_surfaces(state, Layer::Top, scale, &mut layers);
    }

    collect_layer_surfaces(state, Layer::Overlay, scale, &mut layers);

    if let Some(icon_surf) = state.clipboard.dnd_icon.clone() {
        let px = state.seat.pointer_x.round() as i32;
        let py = state.seat.pointer_y.round() as i32;
        collect_surface_tree(&icon_surf, px, py, scale, &mut layers);
    }
    append_cursor_layer(state, scale, &mut layers);

    let (mut layers, covered_opaquely) = cull_occluded_layers(layers, phys_w, phys_h);
    if !covered_opaquely {
        layers.insert(0, solid_black_layer(phys_w, phys_h));
    }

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

    let referenced_cbs: HashSet<u32> = layers
        .iter()
        .filter(|l| l.compose_mode == ROSETTA_COMPOSE_DEVICE && l.cb_handle != 0)
        .map(|l| l.cb_handle)
        .collect();

    BuiltScene {
        layers,
        referenced_cbs,
    }
}

pub(super) fn active_fullscreen_toplevel(state: &CompositorState) -> Option<ToplevelId> {
    let focused = state.shell.focused_toplevel()?;
    state
        .shell
        .toplevels
        .get(&focused)
        .filter(|tl| tl.mapped && !tl.minimized && tl.is_fullscreen())
        .map(|_| focused)
}

pub(super) fn popup_belongs_to_toplevel(
    state: &CompositorState,
    pid: PopupId,
    target: ToplevelId,
) -> bool {
    let mut cur = state
        .shell
        .popups
        .get(&pid)
        .and_then(|p| p.surface.get_parent_surface());
    for _ in 0..16 {
        let Some(surf) = cur else {
            return false;
        };
        if let Some(parent) = get_parent(&surf) {
            cur = Some(parent);
            continue;
        }
        match shell_tag(&surf) {
            Some(ShellSurfaceTag::Toplevel(tid)) => return tid == target,
            Some(ShellSurfaceTag::Popup(parent_pid)) => {
                cur = state
                    .shell
                    .popups
                    .get(&parent_pid)
                    .and_then(|p| p.surface.get_parent_surface());
            }
            _ => return false,
        }
    }
    false
}

fn collect_toplevel_window(
    state: &mut CompositorState,
    tid: ToplevelId,
    scale: f32,
    layers: &mut Vec<RosettaComposeLayer>,
) {
    let Some(wl_surf) = state
        .shell
        .toplevels
        .get(&tid)
        .filter(|tl| tl.mapped && !tl.minimized)
        .map(|tl| tl.surface.wl_surface().clone())
    else {
        return;
    };
    if let Some(titlebar) = super::ssd::build_titlebar_layer(state, tid, scale) {
        layers.push(titlebar);
    }
    let (ox, oy) = toplevel_surface_origin(state, tid);
    collect_surface_tree(&wl_surf, ox, oy, scale, layers);
}

fn collect_popup_window(
    state: &CompositorState,
    pid: PopupId,
    scale: f32,
    layers: &mut Vec<RosettaComposeLayer>,
) {
    if let Some(wl_surf) = state
        .shell
        .popups
        .get(&pid)
        .map(|p| p.surface.wl_surface().clone())
    {
        let (ox, oy) = surface_origin(state, &wl_surf);
        collect_surface_tree(&wl_surf, ox, oy, scale, layers);
    }
}

fn collect_layer_surfaces(
    state: &CompositorState,
    layer: Layer,
    scale: f32,
    layers: &mut Vec<RosettaComposeLayer>,
) {
    for &lid in &state.shell.layer_order {
        let Some(ls) = state.shell.layer_surfaces.get(&lid) else {
            continue;
        };
        if ls.surface.with_cached_state(|c| c.layer) != layer {
            continue;
        }
        let r = layer_surface_rect(state, lid);
        collect_surface_tree(ls.surface.wl_surface(), r.x, r.y, scale, layers);
    }
}

pub(super) fn collect_surface_tree(
    root: &WlSurface,
    ox: i32,
    oy: i32,
    scale: f32,
    layers: &mut Vec<RosettaComposeLayer>,
) {
    with_surface_tree_upward(
        root,
        ((ox, oy), true),
        |_, states, &(origin, is_root)| {
            let cur = if is_root {
                origin
            } else {
                let loc = states
                    .cached_state
                    .get::<SubsurfaceCachedState>()
                    .current()
                    .location;
                (origin.0 + loc.x, origin.1 + loc.y)
            };
            TraversalAction::DoChildren((cur, false))
        },
        |_, states, &(origin, is_root)| {
            let (sx, sy) = if is_root {
                origin
            } else {
                let loc = states
                    .cached_state
                    .get::<SubsurfaceCachedState>()
                    .current()
                    .location;
                (origin.0 + loc.x, origin.1 + loc.y)
            };
            if let Some(layer) = surface_data_to_layer(states, sx, sy, scale) {
                layers.push(layer);
            }
        },
        |_, _, _| true,
    );
}

fn surface_data_to_layer(
    states: &SurfaceData,
    ox: i32,
    oy: i32,
    scale: f32,
) -> Option<RosettaComposeLayer> {
    let (lw, lh) = surface_logical_size_from_data(states)?;
    let dst = (
        (ox as f32 * scale).round() as i32,
        (oy as f32 * scale).round() as i32,
        ((ox + lw) as f32 * scale).round() as i32,
        ((oy + lh) as f32 * scale).round() as i32,
    );
    if dst.2 <= dst.0 || dst.3 <= dst.1 {
        return None;
    }

    enum ContentSnapshot {
        Solid(u8, u8, u8, u8),
        Texture {
            cb_handle: u32,
            buf_size: (i32, i32),
            drm_fourcc: u32,
            y_invert: bool,
            acquire_fence: Option<OwnedFd>,
            damage_rect: Option<PixelRect>,
        },
    }

    let snapshot = with_render_state_from_data(states, |r| {
        let damage_rect = if r.needs_full_present_damage {
            r.needs_full_present_damage = false;
            r.pending_present_damage = None;
            None
        } else {
            r.pending_present_damage.take()
        };
        match &mut r.content {
            SurfaceContent::None => None,
            SurfaceContent::SolidColor { r, g, b, a } => {
                Some(ContentSnapshot::Solid(*r, *g, *b, *a))
            }
            SurfaceContent::Texture {
                cb_handle,
                buf_width,
                buf_height,
                drm_fourcc,
                y_invert,
                acquire_fence,
            } => Some(ContentSnapshot::Texture {
                cb_handle: *cb_handle,
                buf_size: (*buf_width, *buf_height),
                drm_fourcc: *drm_fourcc,
                y_invert: *y_invert,
                acquire_fence: clone_unsignaled_fence(acquire_fence),
                damage_rect,
            }),
        }
    })?;

    match snapshot {
        ContentSnapshot::Solid(r, g, b, a) => Some(solid_color_layer(dst, r, g, b, a)),
        ContentSnapshot::Texture {
            cb_handle,
            buf_size,
            drm_fourcc,
            y_invert,
            acquire_fence,
            damage_rect,
        } => Some(build_texture_layer(
            states,
            dst,
            (lw, lh),
            cb_handle,
            buf_size,
            drm_fourcc,
            y_invert,
            acquire_fence,
            damage_rect,
        )),
    }
}

#[allow(clippy::too_many_arguments)]
fn build_texture_layer(
    states: &SurfaceData,
    dst: (i32, i32, i32, i32),
    logical_size: (i32, i32),
    cb_handle: u32,
    buf_size: (i32, i32),
    drm_fourcc: u32,
    y_invert: bool,
    acquire_fence: Option<OwnedFd>,
    damage_rect: Option<PixelRect>,
) -> RosettaComposeLayer {
    let (buffer_scale, buffer_transform) = {
        let mut guard = states.cached_state.get::<SurfaceAttributes>();
        let cur = guard.current();
        (cur.buffer_scale.max(1), cur.buffer_transform)
    };
    let (src_left, src_top, src_right, src_bottom) = if let Some(src) = states
        .cached_state
        .get::<ViewportCachedState>()
        .current()
        .src
    {
        let bs = f64::from(buffer_scale);
        (
            (src.loc.x * bs) as f32,
            (src.loc.y * bs) as f32,
            ((src.loc.x + src.size.w) * bs) as f32,
            ((src.loc.y + src.size.h) * bs) as f32,
        )
    } else {
        (0.0, 0.0, buf_size.0 as f32, buf_size.1 as f32)
    };
    let (dataspace, hdr_metadata) = if states.cached_state.has::<ColorSurfaceCachedState>() {
        let mut guard = states.cached_state.get::<ColorSurfaceCachedState>();
        let cur = guard.current();
        (cur.dataspace, cur.hdr_metadata)
    } else {
        (ADATASPACE_SRGB, HdrStaticMetadata::default())
    };
    let flags = if states.cached_state.has::<TearingCachedState>()
        && states
            .cached_state
            .get::<TearingCachedState>()
            .current()
            .allow_tearing
    {
        ROSETTA_LAYER_FLAG_ALLOW_TEARING
    } else {
        0
    };
    let opaque = is_opaque_fourcc(drm_fourcc)
        || surface_opaque_covers_all(states, logical_size.0, logical_size.1);
    RosettaComposeLayer {
        cb_handle,
        compose_mode: ROSETTA_COMPOSE_DEVICE,
        dst_left: dst.0,
        dst_top: dst.1,
        dst_right: dst.2,
        dst_bottom: dst.3,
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
        transform: map_transform(buffer_transform, y_invert),
        drm_fourcc,
        dataspace,
        hdr_metadata,
        damage_rect,
        flags,
        acquire_fence,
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

fn solid_black_layer(width: i32, height: i32) -> RosettaComposeLayer {
    solid_color_layer((0, 0, width, height), 0, 0, 0, 255)
}

fn solid_color_layer(
    dst: (i32, i32, i32, i32),
    color_r: u8,
    color_g: u8,
    color_b: u8,
    color_a: u8,
) -> RosettaComposeLayer {
    RosettaComposeLayer {
        cb_handle: 0,
        compose_mode: ROSETTA_COMPOSE_SOLID_COLOR,
        dst_left: dst.0,
        dst_top: dst.1,
        dst_right: dst.2,
        dst_bottom: dst.3,
        src_left: 0.0,
        src_top: 0.0,
        src_right: 0.0,
        src_bottom: 0.0,
        blend_mode: if color_a == 255 {
            ROSETTA_BLEND_NONE
        } else {
            ROSETTA_BLEND_PREMULTIPLIED
        },
        alpha: 1.0,
        color_r,
        color_g,
        color_b,
        color_a,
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
