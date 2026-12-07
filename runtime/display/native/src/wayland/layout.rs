//! Spatial geometry, `zwlr_layer_shell_v1` exclusive zones, window placement, clamping, and
//! Z-order hit-testing across `xdg_toplevel`, `xdg_popup`, layer surfaces, subsurfaces, and SSD.

use smithay::utils::Size;
use smithay::wayland::compositor::{
    SubsurfaceCachedState, TraversalAction, get_parent, with_states, with_surface_tree_downward,
};
use smithay::wayland::shell::wlr_layer::{Anchor, ExclusiveZone, Layer, LayerSurfaceCachedState};
use smithay::wayland::shell::xdg::SurfaceCachedState;
use wayland_server::protocol::wl_surface::WlSurface;

use super::scene::{active_fullscreen_toplevel, popup_belongs_to_toplevel, popup_root_layer};
use super::shell::{LayerSurfaceId, ShellSurfaceTag, ToplevelId, shell_tag};
use super::ssd::{self, SsdHitPart};
use super::state::CompositorState;
use super::surface_state::{
    IRect, surface_contains_input_point, surface_is_mapped, surface_logical_size,
};
use super::wm::{WindowMode, toplevel_titlebar_height};

const CASCADE_STEP: i32 = 32;
const MIN_VISIBLE_X: i32 = 64;
const MIN_VISIBLE_BOTTOM_STRIP: i32 = 24;

#[derive(Clone, Debug, PartialEq)]
pub enum HitResult {
    Surface(WlSurface, (i32, i32), f64, f64),
    Ssd(ToplevelId, SsdHitPart),
}

/// Computes usable logical rectangle after subtracting exclusive zones of mapped layer surfaces.
pub fn usable_rect(state: &CompositorState) -> IRect {
    let mut left = 0i32;
    let mut top = 0i32;
    let mut right = state.output.config.logical_width();
    let mut bottom = state.output.config.logical_height();

    for lid in &state.shell.layer_order {
        let Some(ls) = state.shell.layer_surfaces.get(lid) else {
            continue;
        };
        if !surface_is_mapped(ls.surface.wl_surface()) {
            continue;
        }
        let (ez, anchor, margin) = ls
            .surface
            .with_cached_state(|c| (c.exclusive_zone, c.anchor, c.margin));
        let ExclusiveZone::Exclusive(zone) = ez else {
            continue;
        };
        let zone = zone as i32;
        if zone <= 0 {
            continue;
        }
        if anchor.contains(Anchor::TOP) && !anchor.contains(Anchor::BOTTOM) {
            top = top.saturating_add(zone.saturating_add(margin.top));
        } else if anchor.contains(Anchor::BOTTOM) && !anchor.contains(Anchor::TOP) {
            bottom = bottom.saturating_sub(zone.saturating_add(margin.bottom));
        } else if anchor.contains(Anchor::LEFT) && !anchor.contains(Anchor::RIGHT) {
            left = left.saturating_add(zone.saturating_add(margin.left));
        } else if anchor.contains(Anchor::RIGHT) && !anchor.contains(Anchor::LEFT) {
            right = right.saturating_sub(zone.saturating_add(margin.right));
        }
    }

    IRect {
        x: left,
        y: top,
        width: (right - left).max(1),
        height: (bottom - top).max(1),
    }
}

/// Computes logical `(x, y, w, h)` of a layer surface on the output.
pub fn layer_surface_rect(state: &CompositorState, lid: LayerSurfaceId) -> IRect {
    let out_w = state.output.config.logical_width();
    let out_h = state.output.config.logical_height();
    let Some(ls) = state.shell.layer_surfaces.get(&lid) else {
        return IRect {
            x: 0,
            y: 0,
            width: out_w,
            height: out_h,
        };
    };
    let (buf_w, buf_h) = surface_logical_size(ls.surface.wl_surface())
        .unwrap_or((ls.configured_w.max(1), ls.configured_h.max(1)));
    let (anchor, desired, margin) = ls
        .surface
        .with_cached_state(|c: &LayerSurfaceCachedState| (c.anchor, c.size, c.margin));
    let w = if anchor.anchored_horizontally() {
        (out_w - margin.left - margin.right).max(1)
    } else if desired.w > 0 {
        desired.w
    } else {
        buf_w
    };
    let h = if anchor.anchored_vertically() {
        (out_h - margin.top - margin.bottom).max(1)
    } else if desired.h > 0 {
        desired.h
    } else {
        buf_h
    };
    let x = if anchor.contains(Anchor::LEFT) {
        margin.left
    } else if anchor.contains(Anchor::RIGHT) {
        out_w - margin.right - w
    } else {
        (out_w - w) / 2
    };
    let y = if anchor.contains(Anchor::TOP) {
        margin.top
    } else if anchor.contains(Anchor::BOTTOM) {
        out_h - margin.bottom - h
    } else {
        (out_h - h) / 2
    };
    IRect {
        x,
        y,
        width: w.max(1),
        height: h.max(1),
    }
}

pub fn layer_surface_needs_reconfigure(state: &CompositorState, lid: LayerSurfaceId) -> bool {
    let Some(ls) = state.shell.layer_surfaces.get(&lid) else {
        return false;
    };
    let out_w = state.output.config.logical_width();
    let out_h = state.output.config.logical_height();
    let (anchor, desired, margin) = ls
        .surface
        .with_cached_state(|c: &LayerSurfaceCachedState| (c.anchor, c.size, c.margin));
    let target_w = if anchor.anchored_horizontally() {
        (out_w - margin.left - margin.right).max(1)
    } else if desired.w > 0 {
        desired.w.max(1)
    } else {
        ls.configured_w
    };
    let target_h = if anchor.anchored_vertically() {
        (out_h - margin.top - margin.bottom).max(1)
    } else if desired.h > 0 {
        desired.h.max(1)
    } else {
        ls.configured_h
    };
    target_w != ls.configured_w || target_h != ls.configured_h
}

pub fn send_layer_configure(state: &mut CompositorState, lid: LayerSurfaceId) {
    let r = layer_surface_rect(state, lid);
    let Some(ls) = state.shell.layer_surfaces.get_mut(&lid) else {
        return;
    };
    ls.configured_w = r.width;
    ls.configured_h = r.height;
    let layer_surface = ls.surface.clone();
    if layer_surface.alive() {
        layer_surface.with_pending_state(|s| {
            s.size = Some(Size::from((r.width, r.height)));
        });
        layer_surface.send_configure();
    }
}

/// Effective logical window geometry of an `xdg_surface` (falling back to surface logical size).
pub fn xdg_surface_geometry(surface: &WlSurface) -> IRect {
    let geom = with_states(surface, |states| {
        states
            .cached_state
            .get::<SurfaceCachedState>()
            .current()
            .geometry
    });
    if let Some(g) = geom
        && g.size.w > 0
        && g.size.h > 0
    {
        return IRect {
            x: g.loc.x,
            y: g.loc.y,
            width: g.size.w,
            height: g.size.h,
        };
    }
    let (w, h) = surface_logical_size(surface).unwrap_or((1, 1));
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
    let g = xdg_surface_geometry(tl.surface.wl_surface());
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
    let g = xdg_surface_geometry(tl.surface.wl_surface());
    let (wx, wy) = toplevel_geometry_origin(state, tid);
    (wx - g.x, wy - g.y)
}

/// Logical origin of an xdg surface's *window geometry* (anchor base for `xdg_popup`).
pub fn xdg_geometry_origin(state: &CompositorState, surface: &WlSurface) -> (i32, i32) {
    match shell_tag(surface) {
        Some(ShellSurfaceTag::Toplevel(tid)) => toplevel_geometry_origin(state, tid),
        Some(ShellSurfaceTag::Popup(pid)) => {
            if let Some(p) = state.shell.popups.get(&pid) {
                let (px, py) = p
                    .surface
                    .get_parent_surface()
                    .map(|ps| xdg_geometry_origin(state, &ps))
                    .unwrap_or((0, 0));
                (px + p.rel_x, py + p.rel_y)
            } else {
                (0, 0)
            }
        }
        _ => surface_origin(state, surface),
    }
}

/// Logical buffer origin of any Wayland surface in output space.
pub fn surface_origin(state: &CompositorState, surface: &WlSurface) -> (i32, i32) {
    if let Some(parent) = get_parent(surface) {
        let (px, py) = surface_origin(state, &parent);
        let loc = with_states(surface, |states| {
            states
                .cached_state
                .get::<SubsurfaceCachedState>()
                .current()
                .location
        });
        return (px + loc.x, py + loc.y);
    }
    match shell_tag(surface) {
        Some(ShellSurfaceTag::Toplevel(tid)) => toplevel_surface_origin(state, tid),
        Some(ShellSurfaceTag::Layer(lid)) => {
            let r = layer_surface_rect(state, lid);
            (r.x, r.y)
        }
        Some(ShellSurfaceTag::Popup(pid)) => {
            if let Some(p) = state.shell.popups.get(&pid) {
                let (px, py) = p
                    .surface
                    .get_parent_surface()
                    .map(|ps| xdg_geometry_origin(state, &ps))
                    .unwrap_or((0, 0));
                let geom = with_states(surface, |states| {
                    states
                        .cached_state
                        .get::<SurfaceCachedState>()
                        .current()
                        .geometry
                });
                let (gx, gy) = geom.map_or((0, 0), |g| (g.loc.x, g.loc.y));
                (px + p.rel_x - gx, py + p.rel_y - gy)
            } else {
                (0, 0)
            }
        }
        None => (0, 0),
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
    let Some((wl_surface, mode, parent, th, already_placed)) =
        state.shell.toplevels.get(&tid).map(|tl| {
            (
                tl.surface.wl_surface().clone(),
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
    let geom = xdg_surface_geometry(&wl_surface);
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
        let Some((wl_surface, mode, pos, th, placed)) = state.shell.toplevels.get(&tid).map(|tl| {
            (
                tl.surface.wl_surface().clone(),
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
        let geom = xdg_surface_geometry(&wl_surface);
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
    if let Some(hit) = hit_test_popups(state, lx, ly, |pid| {
        popup_root_layer(state, pid) == Some(Layer::Overlay)
    }) {
        return Some(hit);
    }
    if let Some((surf, orig, x, y)) = hit_test_layer(state, Layer::Overlay, lx, ly) {
        return Some(HitResult::Surface(surf, orig, x, y));
    }
    if let Some(fs_tid) = active_fullscreen_toplevel(state) {
        if let Some(hit) = hit_test_popups(state, lx, ly, |pid| {
            popup_belongs_to_toplevel(state, pid, fs_tid)
        }) {
            return Some(hit);
        }
        if let Some(tl) = state.shell.toplevels.get(&fs_tid) {
            let (ox, oy) = toplevel_surface_origin(state, fs_tid);
            if let Some((hit_surf, orig, x, y)) =
                hit_test_surface_tree(tl.surface.wl_surface(), ox, oy, lx, ly)
            {
                return Some(HitResult::Surface(hit_surf, orig, x, y));
            }
        }
        // Match `scene::build_scene`: an active fullscreen toplevel owns the entire output over
        // its opaque black backdrop, blocking clicks from passing through to hidden panels/windows.
        return None;
    }
    if let Some(hit) = hit_test_popups(state, lx, ly, |pid| {
        popup_root_layer(state, pid) == Some(Layer::Top)
    }) {
        return Some(hit);
    }
    if let Some((surf, orig, x, y)) = hit_test_layer(state, Layer::Top, lx, ly) {
        return Some(HitResult::Surface(surf, orig, x, y));
    }
    if let Some(hit) = hit_test_popups(state, lx, ly, |pid| {
        !matches!(
            popup_root_layer(state, pid),
            Some(Layer::Top | Layer::Overlay)
        )
    }) {
        return Some(hit);
    }
    for &tid in state.shell.toplevel_order.iter().rev() {
        if let Some(tl) = state.shell.toplevels.get(&tid)
            && tl.mapped
            && !tl.minimized
        {
            let (ox, oy) = toplevel_surface_origin(state, tid);
            if let Some((hit_surf, orig, x, y)) =
                hit_test_surface_tree(tl.surface.wl_surface(), ox, oy, lx, ly)
            {
                return Some(HitResult::Surface(hit_surf, orig, x, y));
            }
            if let Some(part) = ssd::hit_test_window_ssd(state, tid, lx, ly) {
                return Some(HitResult::Ssd(tid, part));
            }
        }
    }
    for layer in [Layer::Bottom, Layer::Background] {
        if let Some((surf, orig, x, y)) = hit_test_layer(state, layer, lx, ly) {
            return Some(HitResult::Surface(surf, orig, x, y));
        }
    }
    None
}

fn hit_test_popups(
    state: &CompositorState,
    lx: f64,
    ly: f64,
    pred: impl Fn(super::shell::PopupId) -> bool,
) -> Option<HitResult> {
    for &pid in state.shell.popup_order.iter().rev() {
        if pred(pid)
            && let Some(p) = state.shell.popups.get(&pid)
        {
            let surf = p.surface.wl_surface();
            let (ox, oy) = surface_origin(state, surf);
            if let Some((hit_surf, orig, x, y)) = hit_test_surface_tree(surf, ox, oy, lx, ly) {
                return Some(HitResult::Surface(hit_surf, orig, x, y));
            }
        }
    }
    None
}

/// Hit-tests `(lx, ly)` returning only client Wayland surfaces and their logical origin.
pub fn hit_test_surface(
    state: &CompositorState,
    lx: f64,
    ly: f64,
) -> Option<(WlSurface, (i32, i32))> {
    match hit_test_detailed(state, lx, ly) {
        Some(HitResult::Surface(surf, orig, _, _)) => Some((surf, orig)),
        _ => None,
    }
}

fn hit_test_layer(
    state: &CompositorState,
    layer: Layer,
    lx: f64,
    ly: f64,
) -> Option<(WlSurface, (i32, i32), f64, f64)> {
    for &lid in state.shell.layer_order.iter().rev() {
        let Some(ls) = state.shell.layer_surfaces.get(&lid) else {
            continue;
        };
        if ls.surface.with_cached_state(|c| c.layer) != layer {
            continue;
        }
        let r = layer_surface_rect(state, lid);
        if let Some(hit) = hit_test_surface_tree(ls.surface.wl_surface(), r.x, r.y, lx, ly) {
            return Some(hit);
        }
    }
    None
}

fn hit_test_surface_tree(
    root: &WlSurface,
    ox: i32,
    oy: i32,
    lx: f64,
    ly: f64,
) -> Option<(WlSurface, (i32, i32), f64, f64)> {
    let found = std::cell::RefCell::new(None::<(WlSurface, (i32, i32), f64, f64)>);
    with_surface_tree_downward(
        root,
        ((ox, oy), true),
        |_, states, &(origin, is_root)| {
            if found.borrow().is_some() {
                return TraversalAction::Break;
            }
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
        |surf, states, &(origin, is_root)| {
            if found.borrow().is_some() {
                return;
            }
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
            let local_x = lx - f64::from(sx);
            let local_y = ly - f64::from(sy);
            if surface_contains_input_point(states, local_x, local_y) {
                *found.borrow_mut() = Some((surf.clone(), (sx, sy), local_x, local_y));
            }
        },
        |_, _, _| found.borrow().is_none(),
    );
    found.into_inner()
}
