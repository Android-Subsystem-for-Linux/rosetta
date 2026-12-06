//! Window-stack state, usable area & origin layout, focus cycling, hit-testing,
//! and active-window notifications for xdg-shell and layer-shell surfaces.

use std::collections::HashMap;

use wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1;
use wayland_protocols::xdg::shell::server::{
    xdg_popup::XdgPopup,
    xdg_surface::XdgSurface,
    xdg_toplevel::{State as ToplevelState, XdgToplevel},
};
use wayland_protocols_wlr::layer_shell::v1::server::{
    zwlr_layer_shell_v1::Layer,
    zwlr_layer_surface_v1::{Anchor as LayerAnchor, KeyboardInteractivity, ZwlrLayerSurfaceV1},
};
use wayland_server::Resource;

pub use super::layer_shell::{layer_surface_rect, send_layer_configure, usable_rect};
use super::state::CompositorState;
use super::surface::{IRect, SurfaceId, SurfaceRole};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct XdgSurfaceId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ToplevelId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PopupId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PositionerId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LayerSurfaceId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DecorationId(pub u64);

pub struct XdgSurfaceData {
    pub surface_id: SurfaceId,
    pub resource: XdgSurface,
    pub initial_configure_sent: bool,
    pub geometry: Option<IRect>,
    pub toplevel_id: Option<ToplevelId>,
    pub popup_id: Option<PopupId>,
}

pub struct ToplevelData {
    pub id: ToplevelId,
    pub xdg_surface_id: XdgSurfaceId,
    pub surface_id: SurfaceId,
    pub resource: XdgToplevel,
    pub fullscreen: bool,
    pub activated: bool,
    pub mapped: bool,
}

pub struct PopupData {
    pub id: PopupId,
    pub xdg_surface_id: XdgSurfaceId,
    pub surface_id: SurfaceId,
    pub parent_surface_id: Option<SurfaceId>,
    pub resource: XdgPopup,
    pub rel_x: i32,
    pub rel_y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Copy, Default)]
pub struct PositionerData {
    pub width: i32,
    pub height: i32,
    pub anchor_rect: IRect,
    pub anchor: u32,
    pub gravity: u32,
    pub offset_x: i32,
    pub offset_y: i32,
}

pub struct LayerSurfaceData {
    pub id: LayerSurfaceId,
    pub surface_id: SurfaceId,
    pub resource: ZwlrLayerSurfaceV1,
    pub layer: Layer,
    pub anchor: LayerAnchor,
    pub desired_w: u32,
    pub desired_h: u32,
    pub exclusive_zone: i32,
    pub margin_top: i32,
    pub margin_right: i32,
    pub margin_bottom: i32,
    pub margin_left: i32,
    pub keyboard_interactivity: KeyboardInteractivity,
    pub initial_configure_sent: bool,
    pub configured_w: i32,
    pub configured_h: i32,
}

#[derive(Default)]
pub struct ShellState {
    pub xdg_surfaces: HashMap<XdgSurfaceId, XdgSurfaceData>,
    pub toplevels: HashMap<ToplevelId, ToplevelData>,
    /// Stacking order: back of Vec is topmost / most recently focused.
    pub toplevel_order: Vec<ToplevelId>,
    pub popups: HashMap<PopupId, PopupData>,
    pub popup_order: Vec<PopupId>,
    pub positioners: HashMap<PositionerId, PositionerData>,
    pub layer_surfaces: HashMap<LayerSurfaceId, LayerSurfaceData>,
    pub layer_order: Vec<LayerSurfaceId>,
    pub decorations: HashMap<DecorationId, (ZxdgToplevelDecorationV1, ToplevelId)>,
    pub last_reported_active_windows: i32,
}

impl ShellState {
    pub fn focused_toplevel(&self) -> Option<ToplevelId> {
        self.toplevel_order
            .iter()
            .rev()
            .copied()
            .find(|id| self.toplevels.get(id).is_some_and(|t| t.mapped))
    }

    pub fn mapped_toplevel_count(&self) -> usize {
        self.toplevels.values().filter(|t| t.mapped).count()
    }
}

/// Computes logical top-left origin of a toplevel surface (centering fixed-size windows without
/// stretching them across the usable viewport).
pub fn toplevel_origin(state: &CompositorState, tid: ToplevelId) -> (i32, i32) {
    let Some(tl) = state.shell.toplevels.get(&tid) else {
        return (0, 0);
    };
    let area = if tl.fullscreen {
        IRect {
            x: 0,
            y: 0,
            width: state.output.config.logical_width(),
            height: state.output.config.logical_height(),
        }
    } else {
        usable_rect(state)
    };
    let (surf_w, surf_h) = state
        .surfaces
        .get(&tl.surface_id)
        .and_then(|s| s.logical_size())
        .unwrap_or((area.width, area.height));
    let x = area.x + ((area.width - surf_w) / 2).max(0);
    let y = area.y + ((area.height - surf_h) / 2).max(0);
    (x, y)
}

pub fn surface_origin(state: &CompositorState, sid: SurfaceId) -> (i32, i32) {
    let Some(surf) = state.surfaces.get(&sid) else {
        return (0, 0);
    };
    match surf.role {
        SurfaceRole::Toplevel(tid) => toplevel_origin(state, tid),
        SurfaceRole::Layer(lid) => {
            let r = layer_surface_rect(state, lid);
            (r.x, r.y)
        }
        SurfaceRole::Popup(pid) => {
            if let Some(p) = state.shell.popups.get(&pid) {
                let (px, py) = p
                    .parent_surface_id
                    .map(|ps| surface_origin(state, ps))
                    .unwrap_or((0, 0));
                (px + p.rel_x, py + p.rel_y)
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

pub fn on_surface_committed(state: &mut CompositorState, sid: SurfaceId) {
    let Some(role) = state.surfaces.get(&sid).map(|s| s.role) else {
        return;
    };
    let is_mapped = state.surfaces.get(&sid).is_some_and(|s| s.is_mapped());
    match role {
        SurfaceRole::Toplevel(tid) => {
            let needs_initial = state
                .shell
                .toplevels
                .get(&tid)
                .and_then(|t| state.shell.xdg_surfaces.get(&t.xdg_surface_id))
                .is_some_and(|x| !x.initial_configure_sent);
            if needs_initial {
                send_toplevel_configure(state, tid, true);
            }
            let newly_mapped = state.shell.toplevels.get_mut(&tid).is_some_and(|tl| {
                let was = tl.mapped;
                tl.mapped = is_mapped;
                !was && is_mapped
            });
            if newly_mapped {
                focus_toplevel(state, tid);
            }
            notify_active_windows(state);
        }
        SurfaceRole::Popup(pid) => {
            let needs_initial = state
                .shell
                .popups
                .get(&pid)
                .and_then(|p| state.shell.xdg_surfaces.get(&p.xdg_surface_id))
                .is_some_and(|x| !x.initial_configure_sent);
            if needs_initial {
                send_popup_configure(state, pid);
            }
        }
        SurfaceRole::Layer(lid) => {
            let needs_initial = state
                .shell
                .layer_surfaces
                .get(&lid)
                .is_some_and(|l| !l.initial_configure_sent);
            if needs_initial {
                send_layer_configure(state, lid);
            }
            if is_mapped {
                let exclusive_kbd =
                    state.shell.layer_surfaces.get(&lid).is_some_and(|l| {
                        l.keyboard_interactivity == KeyboardInteractivity::Exclusive
                    });
                if exclusive_kbd {
                    super::seat::set_keyboard_focus(state, Some(sid));
                }
                reconfigure_all_toplevels(state);
            }
            notify_active_windows(state);
        }
        SurfaceRole::None
        | SurfaceRole::Subsurface(_)
        | SurfaceRole::Cursor
        | SurfaceRole::DragIcon => {}
    }
}

pub fn on_surface_unmapped(state: &mut CompositorState, sid: SurfaceId) {
    let Some(role) = state.surfaces.get(&sid).map(|s| s.role) else {
        return;
    };
    if let SurfaceRole::Toplevel(tid) = role {
        let was_focused = state.shell.focused_toplevel() == Some(tid);
        if let Some(tl) = state.shell.toplevels.get_mut(&tid) {
            tl.mapped = false;
            tl.activated = false;
        }
        if was_focused {
            if let Some(next) = state.shell.focused_toplevel() {
                focus_toplevel(state, next);
            } else {
                super::seat::set_keyboard_focus(state, None);
            }
        }
    }
    notify_active_windows(state);
}

pub fn on_surface_destroyed(state: &mut CompositorState, sid: SurfaceId) {
    let tid_match = state
        .shell
        .toplevels
        .iter()
        .find_map(|(&id, t)| (t.surface_id == sid).then_some(id));
    if let Some(tid) = tid_match {
        remove_toplevel(state, tid);
    }
    let pid_match = state
        .shell
        .popups
        .iter()
        .find_map(|(&id, p)| (p.surface_id == sid).then_some(id));
    if let Some(pid) = pid_match {
        state.shell.popups.remove(&pid);
        state.shell.popup_order.retain(|id| *id != pid);
    }
    let lid_match = state
        .shell
        .layer_surfaces
        .iter()
        .find_map(|(&id, l)| (l.surface_id == sid).then_some(id));
    if let Some(lid) = lid_match {
        state.shell.layer_surfaces.remove(&lid);
        state.shell.layer_order.retain(|id| *id != lid);
        reconfigure_all_toplevels(state);
    }
    notify_active_windows(state);
}

pub fn reconfigure_all_surfaces(state: &mut CompositorState) {
    let lids: Vec<LayerSurfaceId> = state.shell.layer_order.clone();
    for lid in lids {
        send_layer_configure(state, lid);
    }
    reconfigure_all_toplevels(state);
}

pub fn reconfigure_all_toplevels(state: &mut CompositorState) {
    let tids: Vec<ToplevelId> = state.shell.toplevel_order.clone();
    let focused = state.shell.focused_toplevel();
    for tid in tids {
        send_toplevel_configure(state, tid, focused == Some(tid));
    }
}

pub fn focus_toplevel(state: &mut CompositorState, target: ToplevelId) {
    if !state.shell.toplevels.contains_key(&target) {
        return;
    }
    state.shell.toplevel_order.retain(|id| *id != target);
    state.shell.toplevel_order.push(target);
    let ids: Vec<ToplevelId> = state.shell.toplevel_order.clone();
    for tid in ids {
        let should_activate = tid == target;
        let changed = state
            .shell
            .toplevels
            .get(&tid)
            .is_some_and(|t| t.activated != should_activate);
        if changed {
            send_toplevel_configure(state, tid, should_activate);
        }
    }
    if let Some(sid) = state.shell.toplevels.get(&target).map(|t| t.surface_id) {
        super::seat::set_keyboard_focus(state, Some(sid));
    }
    state.mark_scene_dirty();
}

pub fn cycle_focus(state: &mut CompositorState) {
    let mapped: Vec<ToplevelId> = state
        .shell
        .toplevel_order
        .iter()
        .copied()
        .filter(|id| state.shell.toplevels.get(id).is_some_and(|t| t.mapped))
        .collect();
    if mapped.len() < 2 {
        return;
    }
    // Move current top to the bottom and focus the next topmost window.
    let current = *mapped.last().unwrap();
    state.shell.toplevel_order.retain(|id| *id != current);
    state.shell.toplevel_order.insert(0, current);
    if let Some(next) = state.shell.focused_toplevel() {
        focus_toplevel(state, next);
    }
}

pub fn close_focused(state: &mut CompositorState) {
    if let Some(tid) = state.shell.focused_toplevel()
        && let Some(tl) = state.shell.toplevels.get(&tid)
        && tl.resource.is_alive()
    {
        tl.resource.close();
    }
}

/// Hit-tests `(lx, ly)` in logical output space top-to-bottom, returning `(surface_id, local_x, local_y)`.
pub fn hit_test(state: &CompositorState, lx: f64, ly: f64) -> Option<(SurfaceId, f64, f64)> {
    for layer in [Layer::Overlay, Layer::Top] {
        if let Some(hit) = hit_test_layer(state, layer, lx, ly) {
            return Some(hit);
        }
    }
    for &pid in state.shell.popup_order.iter().rev() {
        if let Some(p) = state.shell.popups.get(&pid) {
            let (ox, oy) = surface_origin(state, p.surface_id);
            if let Some(hit) = hit_test_surface_tree(state, p.surface_id, ox, oy, lx, ly) {
                return Some(hit);
            }
        }
    }
    for &tid in state.shell.toplevel_order.iter().rev() {
        if let Some(tl) = state.shell.toplevels.get(&tid)
            && tl.mapped
        {
            let (ox, oy) = toplevel_origin(state, tid);
            if let Some(hit) = hit_test_surface_tree(state, tl.surface_id, ox, oy, lx, ly) {
                return Some(hit);
            }
        }
    }
    for layer in [Layer::Bottom, Layer::Background] {
        if let Some(hit) = hit_test_layer(state, layer, lx, ly) {
            return Some(hit);
        }
    }
    None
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

pub(super) fn send_toplevel_configure(
    state: &mut CompositorState,
    tid: ToplevelId,
    activated: bool,
) {
    let area = usable_rect(state);
    let out_w = state.output.config.logical_width();
    let out_h = state.output.config.logical_height();
    let serial = state.next_serial();

    let (xdg_id, tl_res, fullscreen) = match state.shell.toplevels.get_mut(&tid) {
        Some(tl) => {
            tl.activated = activated;
            (tl.xdg_surface_id, tl.resource.clone(), tl.fullscreen)
        }
        None => return,
    };
    let (w, h, states) = if fullscreen {
        let mut s = vec![ToplevelState::Fullscreen as u32];
        if activated {
            s.push(ToplevelState::Activated as u32);
        }
        (out_w, out_h, s)
    } else {
        let mut s = vec![ToplevelState::Maximized as u32];
        if activated {
            s.push(ToplevelState::Activated as u32);
        }
        (area.width, area.height, s)
    };
    let raw_states: Vec<u8> = states.into_iter().flat_map(u32::to_ne_bytes).collect();
    if tl_res.is_alive() {
        tl_res.configure(w, h, raw_states);
    }
    if let Some(xdg) = state.shell.xdg_surfaces.get_mut(&xdg_id) {
        xdg.initial_configure_sent = true;
        if xdg.resource.is_alive() {
            xdg.resource.configure(serial);
        }
    }
}

pub(super) fn send_popup_configure(state: &mut CompositorState, pid: PopupId) {
    let serial = state.next_serial();
    let Some(p) = state.shell.popups.get(&pid) else {
        return;
    };
    let xdg_id = p.xdg_surface_id;
    if p.resource.is_alive() {
        p.resource.configure(p.rel_x, p.rel_y, p.width, p.height);
    }
    if let Some(xdg) = state.shell.xdg_surfaces.get_mut(&xdg_id) {
        xdg.initial_configure_sent = true;
        if xdg.resource.is_alive() {
            xdg.resource.configure(serial);
        }
    }
}

pub(super) fn remove_toplevel(state: &mut CompositorState, tid: ToplevelId) {
    let was_focused = state.shell.focused_toplevel() == Some(tid);
    state.shell.toplevels.remove(&tid);
    state.shell.toplevel_order.retain(|id| *id != tid);
    if was_focused {
        if let Some(next) = state.shell.focused_toplevel() {
            focus_toplevel(state, next);
        } else {
            super::seat::set_keyboard_focus(state, None);
        }
    }
    notify_active_windows(state);
    state.mark_scene_dirty();
}

pub fn notify_active_windows(state: &mut CompositorState) {
    let mapped_toplevels = state.shell.toplevels.values().filter(|t| t.mapped).count();
    let mapped_layers = state
        .shell
        .layer_surfaces
        .values()
        .filter(|l| {
            state
                .surfaces
                .get(&l.surface_id)
                .is_some_and(|s| s.is_mapped())
        })
        .count();
    let count = (mapped_toplevels + mapped_layers) as i32;
    if count != state.shell.last_reported_active_windows {
        state.shell.last_reported_active_windows = count;
        state.events.on_active_windows(count);
    }
}
