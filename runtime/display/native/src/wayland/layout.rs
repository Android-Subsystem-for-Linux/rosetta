//! Spatial geometry, window placement, clamping, and Z-order hit-testing across
//! `xdg_toplevel`, `xdg_popup`, `zwlr_layer_surface_v1`, subsurfaces, and SSD chrome.

use wayland_protocols_wlr::layer_shell::v1::server::zwlr_layer_shell_v1::Layer;

use super::layer_shell::{layer_surface_rect, usable_rect};
use super::scene::{active_fullscreen_toplevel, popup_belongs_to_toplevel};
use super::shell::{ToplevelId, XdgSurfaceId};
use super::ssd::{self, SsdHitPart};
use super::state::CompositorState;
use super::surface::{IRect, SurfaceId, SurfaceRole};
use super::wm::{WindowMode, toplevel_titlebar_height};

const CASCADE_STEP: i32 = 32;
const MIN_VISIBLE_X: i32 = 64;
const MIN_VISIBLE_BOTTOM_STRIP: i32 = 24;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HitResult {
    Surface(SurfaceId, f64, f64),
    Ssd(ToplevelId, SsdHitPart),
}

/// Effective logical window geometry of an `xdg_surface` (falling back to surface logical size).
pub fn xdg_surface_geometry(state: &CompositorState, xid: XdgSurfaceId, sid: SurfaceId) -> IRect {
    if let Some(g) = state
        .shell
        .xdg_surfaces
        .get(&xid)
        .and_then(|x| x.geometry)
        .filter(|g| g.width > 0 && g.height > 0)
    {
        return g;
    }
    let (w, h) = state
        .surfaces
        .get(&sid)
        .and_then(|s| s.logical_size())
        .unwrap_or((1, 1));
    IRect {
        x: 0,
        y: 0,
        width: w.max(1),
        height: h.max(1),
    }
}

/// Logical top-left origin of a toplevel's window geometry (below any SSD titlebar).
pub fn toplevel_geometry_origin(state: &CompositorState, tid: ToplevelId) -> (i32, i32) {
    let Some(tl) = state.shell.toplevels.get(&tid) else {
        return (0, 0);
    };
    let th = toplevel_titlebar_height(tl);
    match tl.mode {
        WindowMode::Fullscreen => (0, 0),
        WindowMode::Maximized | WindowMode::TiledLeft => {
            let area = usable_rect(state);
            (area.x, area.y + th)
        }
        WindowMode::TiledRight => {
            let area = usable_rect(state);
            let half_w = (area.width / 2).max(1);
            (area.x + half_w, area.y + th)
        }
        WindowMode::Floating => tl.pos,
    }
}

/// Client content geometry rectangle in logical output space (`(wx, wy, gw, gh)`).
pub fn toplevel_geometry_rect(state: &CompositorState, tid: ToplevelId) -> IRect {
    let Some(tl) = state.shell.toplevels.get(&tid) else {
        return IRect::default();
    };
    let g = xdg_surface_geometry(state, tl.xdg_surface_id, tl.surface_id);
    let (wx, wy) = toplevel_geometry_origin(state, tid);
    IRect {
        x: wx,
        y: wy,
        width: g.width,
        height: g.height,
    }
}

/// Logical origin of a toplevel's `wl_surface` buffer (`(wx - geom.x, wy - geom.y)`),
/// compensating for CSD drop-shadow margins declared via `xdg_surface.set_window_geometry`.
pub fn toplevel_surface_origin(state: &CompositorState, tid: ToplevelId) -> (i32, i32) {
    let Some(tl) = state.shell.toplevels.get(&tid) else {
        return (0, 0);
    };
    let g = xdg_surface_geometry(state, tl.xdg_surface_id, tl.surface_id);
    let (wx, wy) = toplevel_geometry_origin(state, tid);
    (wx - g.x, wy - g.y)
}

/// Logical origin of an xdg surface's *window geometry* (anchor base for `xdg_popup`).
pub fn xdg_geometry_origin(state: &CompositorState, sid: SurfaceId) -> (i32, i32) {
    let Some(surf) = state.surfaces.get(&sid) else {
        return (0, 0);
    };
    match surf.role {
        SurfaceRole::Toplevel(tid) => toplevel_geometry_origin(state, tid),
        SurfaceRole::Popup(pid) => {
            if let Some(p) = state.shell.popups.get(&pid) {
                let (px, py) = p
                    .parent_surface_id
                    .map(|ps| xdg_geometry_origin(state, ps))
                    .unwrap_or((0, 0));
                (px + p.rel_x, py + p.rel_y)
            } else {
                (0, 0)
            }
        }
        _ => surface_origin(state, sid),
    }
}

/// Logical buffer origin of any Wayland surface in output space.
pub fn surface_origin(state: &CompositorState, sid: SurfaceId) -> (i32, i32) {
    let Some(surf) = state.surfaces.get(&sid) else {
        return (0, 0);
    };
    match surf.role {
        SurfaceRole::Toplevel(tid) => toplevel_surface_origin(state, tid),
        SurfaceRole::Layer(lid) => {
            let r = layer_surface_rect(state, lid);
            (r.x, r.y)
        }
        SurfaceRole::Popup(pid) => {
            if let Some(p) = state.shell.popups.get(&pid) {
                let (px, py) = p
                    .parent_surface_id
                    .map(|ps| xdg_geometry_origin(state, ps))
                    .unwrap_or((0, 0));
                let geom = state
                    .shell
                    .xdg_surfaces
                    .get(&p.xdg_surface_id)
                    .and_then(|x| x.geometry);
                let (gx, gy) = geom.map_or((0, 0), |g| (g.x, g.y));
                (px + p.rel_x - gx, py + p.rel_y - gy)
            } else {
                (0, 0)
            }
        }
        SurfaceRole::Subsurface(sub_id) => {
            if let Some(sub) = state.subsurfaces.get(&sub_id) {
                let (px, py) = surface_origin(state, sub.parent_id);
                (px + sub.x, py + sub.y)
            } else {
                (0, 0)
            }
        }
        SurfaceRole::None | SurfaceRole::Cursor | SurfaceRole::DragIcon => (0, 0),
    }
}

/// Clamps a floating window's client-geometry origin so its titlebar/top edge stays reachable.
pub fn clamp_floating_pos(
    state: &CompositorState,
    pos: (i32, i32),
    geom_size: (i32, i32),
    titlebar_h: i32,
) -> (i32, i32) {
    let area = usable_rect(state);
    let (gw, _) = geom_size;
    let visible_x = MIN_VISIBLE_X.min(gw.max(1));
    let min_x = area.x - gw + visible_x;
    let max_x = area.x + area.width - visible_x;
    let x = if min_x <= max_x {
        pos.0.clamp(min_x, max_x)
    } else {
        area.x
    };
    let min_y = area.y + titlebar_h;
    let max_y = (area.y + area.height - MIN_VISIBLE_BOTTOM_STRIP).max(min_y);
    let y = pos.1.clamp(min_y, max_y);
    (x, y)
}

/// Computes and stores the initial floating origin when a toplevel maps for the first time.
pub fn place_initial_toplevel(state: &mut CompositorState, tid: ToplevelId) {
    let Some((xid, sid, mode, parent, th, already_placed)) =
        state.shell.toplevels.get(&tid).map(|tl| {
            (
                tl.xdg_surface_id,
                tl.surface_id,
                tl.mode,
                tl.parent,
                toplevel_titlebar_height(tl),
                tl.placed,
            )
        })
    else {
        return;
    };
    if already_placed {
        return;
    }
    let geom = xdg_surface_geometry(state, xid, sid);
    let area = usable_rect(state);

    let pos = if mode != WindowMode::Floating {
        toplevel_geometry_origin(state, tid)
    } else if let Some(parent_tid) = parent
        && state
            .shell
            .toplevels
            .get(&parent_tid)
            .is_some_and(|p| p.mapped && !p.minimized)
    {
        let pr = toplevel_geometry_rect(state, parent_tid);
        let raw = (
            pr.x + (pr.width - geom.width) / 2,
            pr.y + (pr.height - geom.height) / 2,
        );
        clamp_floating_pos(state, raw, (geom.width, geom.height), th)
    } else {
        let other_visible_floating = state.shell.toplevels.values().any(|t| {
            t.id != tid && t.mapped && !t.minimized && t.mode == WindowMode::Floating && t.placed
        });
        let raw = if !other_visible_floating {
            let cx = area.x + ((area.width - geom.width) / 2).max(0);
            let cy = area.y + th + ((area.height - th - geom.height) / 2).max(0);
            state.shell.last_cascade = Some((cx, cy));
            (cx, cy)
        } else {
            let (prev_x, prev_y) = state
                .shell
                .last_cascade
                .unwrap_or((area.x + CASCADE_STEP, area.y + th + CASCADE_STEP));
            let mut nx = prev_x + CASCADE_STEP;
            let mut ny = prev_y + CASCADE_STEP;
            if nx + geom.width > area.x + area.width || ny + geom.height > area.y + area.height {
                nx = area.x + CASCADE_STEP;
                ny = area.y + th + CASCADE_STEP;
            }
            state.shell.last_cascade = Some((nx, ny));
            (nx, ny)
        };
        clamp_floating_pos(state, raw, (geom.width, geom.height), th)
    };

    if let Some(tl) = state.shell.toplevels.get_mut(&tid) {
        tl.pos = pos;
        tl.placed = true;
    }
}

pub fn clamp_all_floating_windows(state: &mut CompositorState) {
    let area = usable_rect(state);
    let ids: Vec<ToplevelId> = state.shell.toplevel_order.clone();
    for tid in ids {
        let Some((xid, sid, mode, pos, th, placed)) = state.shell.toplevels.get(&tid).map(|tl| {
            (
                tl.xdg_surface_id,
                tl.surface_id,
                tl.mode,
                tl.pos,
                toplevel_titlebar_height(tl),
                tl.placed,
            )
        }) else {
            continue;
        };
        if mode != WindowMode::Floating || !placed {
            continue;
        }
        let geom = xdg_surface_geometry(state, xid, sid);
        let max_x = (area.x + area.width - geom.width).max(area.x);
        let min_y = area.y + th;
        let max_y = (area.y + area.height - geom.height).max(min_y);
        let clamped = (pos.0.clamp(area.x, max_x), pos.1.clamp(min_y, max_y));
        if let Some(tl) = state.shell.toplevels.get_mut(&tid) {
            tl.pos = clamped;
        }
    }
}

/// Hit-tests `(lx, ly)` in logical output space top-to-bottom, matching `scene::build_scene`
/// and including host-drawn SSD titlebars / 8 dp resize borders in exact window Z-order.
pub fn hit_test_detailed(state: &CompositorState, lx: f64, ly: f64) -> Option<HitResult> {
    if let Some((sid, x, y)) = hit_test_layer(state, Layer::Overlay, lx, ly) {
        return Some(HitResult::Surface(sid, x, y));
    }
    let active_fs = active_fullscreen_toplevel(state);
    if let Some(fs_tid) = active_fs {
        for &pid in state.shell.popup_order.iter().rev() {
            if popup_belongs_to_toplevel(state, pid, fs_tid)
                && let Some(p) = state.shell.popups.get(&pid)
            {
                let (ox, oy) = surface_origin(state, p.surface_id);
                if let Some((sid, x, y)) =
                    hit_test_surface_tree(state, p.surface_id, ox, oy, lx, ly)
                {
                    return Some(HitResult::Surface(sid, x, y));
                }
            }
        }
        if let Some(tl) = state.shell.toplevels.get(&fs_tid) {
            let (ox, oy) = toplevel_surface_origin(state, fs_tid);
            if let Some((sid, x, y)) = hit_test_surface_tree(state, tl.surface_id, ox, oy, lx, ly) {
                return Some(HitResult::Surface(sid, x, y));
            }
        }
    }
    if let Some((sid, x, y)) = hit_test_layer(state, Layer::Top, lx, ly) {
        return Some(HitResult::Surface(sid, x, y));
    }
    for &pid in state.shell.popup_order.iter().rev() {
        if active_fs.is_some_and(|fs| popup_belongs_to_toplevel(state, pid, fs)) {
            continue;
        }
        if let Some(p) = state.shell.popups.get(&pid) {
            let (ox, oy) = surface_origin(state, p.surface_id);
            if let Some((sid, x, y)) = hit_test_surface_tree(state, p.surface_id, ox, oy, lx, ly) {
                return Some(HitResult::Surface(sid, x, y));
            }
        }
    }
    for &tid in state.shell.toplevel_order.iter().rev() {
        if Some(tid) == active_fs {
            continue;
        }
        if let Some(tl) = state.shell.toplevels.get(&tid)
            && tl.mapped
            && !tl.minimized
        {
            let (ox, oy) = toplevel_surface_origin(state, tid);
            if let Some((sid, x, y)) = hit_test_surface_tree(state, tl.surface_id, ox, oy, lx, ly) {
                return Some(HitResult::Surface(sid, x, y));
            }
            if let Some(part) = ssd::hit_test_window_ssd(state, tid, lx, ly) {
                return Some(HitResult::Ssd(tid, part));
            }
        }
    }
    for layer in [Layer::Bottom, Layer::Background] {
        if let Some((sid, x, y)) = hit_test_layer(state, layer, lx, ly) {
            return Some(HitResult::Surface(sid, x, y));
        }
    }
    None
}

/// Hit-tests `(lx, ly)` returning only client Wayland surfaces (ignoring SSD chrome).
pub fn hit_test(state: &CompositorState, lx: f64, ly: f64) -> Option<(SurfaceId, f64, f64)> {
    match hit_test_detailed(state, lx, ly) {
        Some(HitResult::Surface(sid, x, y)) => Some((sid, x, y)),
        _ => None,
    }
}

fn hit_test_layer(
    state: &CompositorState,
    layer: Layer,
    lx: f64,
    ly: f64,
) -> Option<(SurfaceId, f64, f64)> {
    for &lid in state.shell.layer_order.iter().rev() {
        if let Some(ls) = state.shell.layer_surfaces.get(&lid)
            && ls.layer == layer
        {
            let r = layer_surface_rect(state, lid);
            if let Some(hit) = hit_test_surface_tree(state, ls.surface_id, r.x, r.y, lx, ly) {
                return Some(hit);
            }
        }
    }
    None
}

fn hit_test_surface_tree(
    state: &CompositorState,
    sid: SurfaceId,
    ox: i32,
    oy: i32,
    lx: f64,
    ly: f64,
) -> Option<(SurfaceId, f64, f64)> {
    let surf = state.surfaces.get(&sid)?;
    for &sub_id in surf.subsurfaces_above.iter().rev() {
        if let Some(sub) = state.subsurfaces.get(&sub_id)
            && let Some(hit) =
                hit_test_surface_tree(state, sub.surface_id, ox + sub.x, oy + sub.y, lx, ly)
        {
            return Some(hit);
        }
    }
    let local_x = lx - f64::from(ox);
    let local_y = ly - f64::from(oy);
    if surf.is_mapped() && surf.contains_input_point(local_x, local_y) {
        return Some((sid, local_x, local_y));
    }
    for &sub_id in surf.subsurfaces_below.iter().rev() {
        if let Some(sub) = state.subsurfaces.get(&sub_id)
            && let Some(hit) =
                hit_test_surface_tree(state, sub.surface_id, ox + sub.x, oy + sub.y, lx, ly)
        {
            return Some(hit);
        }
    }
    None
}
