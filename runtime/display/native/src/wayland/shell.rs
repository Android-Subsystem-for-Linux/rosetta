//! Window-stack state, lifecycle transitions, focus cycling,
//! and active-window notifications for xdg-shell and layer-shell surfaces.

use std::collections::{HashMap, VecDeque};

use wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1;
use wayland_protocols::xdg::shell::server::{
    xdg_popup::XdgPopup, xdg_surface::XdgSurface, xdg_toplevel::XdgToplevel,
};
use wayland_protocols_wlr::layer_shell::v1::server::{
    zwlr_layer_shell_v1::Layer,
    zwlr_layer_surface_v1::{Anchor as LayerAnchor, KeyboardInteractivity, ZwlrLayerSurfaceV1},
};
use wayland_server::Resource;

pub use super::layer_shell::{layer_surface_rect, send_layer_configure, usable_rect};
use super::layout;
use super::ssd;
use super::state::CompositorState;
use super::surface::{IRect, SurfaceId, SurfaceRole};
use super::wm::{self, DecorationState, PendingConfigure, ResizeAnchor, WindowMode};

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
    pub pending_geometry: Option<IRect>,
    pub geometry: Option<IRect>,
    pub last_acked_serial: u32,
    pub toplevel_id: Option<ToplevelId>,
    pub popup_id: Option<PopupId>,
}

pub struct ToplevelData {
    pub id: ToplevelId,
    pub xdg_surface_id: XdgSurfaceId,
    pub surface_id: SurfaceId,
    pub resource: XdgToplevel,
    pub mode: WindowMode,
    pub minimized: bool,
    pub activated: bool,
    pub mapped: bool,
    pub title: String,
    pub app_id: String,
    pub parent: Option<ToplevelId>,
    pub min_size: (i32, i32),
    pub max_size: (i32, i32),
    pub is_modal: bool,
    pub decoration: DecorationState,
    pub pos: (i32, i32),
    pub placed: bool,
    pub saved_floating_rect: Option<IRect>,
    pub capabilities_sent: bool,
    pub pending_configures: VecDeque<PendingConfigure>,
    pub acked_anchor: Option<ResizeAnchor>,
}

impl ToplevelData {
    pub fn is_fullscreen(&self) -> bool {
        self.mode == WindowMode::Fullscreen
    }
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
    pub last_cascade: Option<(i32, i32)>,
    pub last_reported_active_windows: i32,
}

impl ShellState {
    pub fn focused_toplevel(&self) -> Option<ToplevelId> {
        self.toplevel_order.iter().rev().copied().find(|id| {
            self.toplevels
                .get(id)
                .is_some_and(|t| t.mapped && !t.minimized)
        })
    }

    pub fn mapped_toplevel_count(&self) -> usize {
        self.toplevels.values().filter(|t| t.mapped).count()
    }
}

fn latch_xdg_geometry(state: &mut CompositorState, xid: XdgSurfaceId) {
    if let Some(xdg) = state.shell.xdg_surfaces.get_mut(&xid)
        && let Some(g) = xdg.pending_geometry.take()
        && g.width > 0
        && g.height > 0
    {
        xdg.geometry = Some(g);
    }
}

pub fn on_surface_committed(state: &mut CompositorState, sid: SurfaceId) {
    let Some(role) = state.surfaces.get(&sid).map(|s| s.role) else {
        return;
    };
    let is_mapped = state.surfaces.get(&sid).is_some_and(|s| s.is_mapped());
    match role {
        SurfaceRole::Toplevel(tid) => {
            if let Some(xid) = state.shell.toplevels.get(&tid).map(|t| t.xdg_surface_id) {
                latch_xdg_geometry(state, xid);
            }
            wm::apply_acked_configure_on_commit(state, tid);
            let needs_initial = state
                .shell
                .toplevels
                .get(&tid)
                .and_then(|t| state.shell.xdg_surfaces.get(&t.xdg_surface_id))
                .is_some_and(|x| !x.initial_configure_sent);
            if needs_initial {
                wm::send_toplevel_configure(state, tid, true, None, false, None);
            }
            let newly_mapped = state.shell.toplevels.get_mut(&tid).is_some_and(|tl| {
                let was = tl.mapped;
                tl.mapped = is_mapped;
                !was && is_mapped
            });
            if newly_mapped {
                layout::place_initial_toplevel(state, tid);
                focus_toplevel(state, tid);
                super::foreign_toplevel::on_toplevel_mapped(state, tid);
            }
            notify_active_windows(state);
        }
        SurfaceRole::Popup(pid) => {
            if let Some(xid) = state.shell.popups.get(&pid).map(|p| p.xdg_surface_id) {
                latch_xdg_geometry(state, xid);
            }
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
        super::grab::cancel_grab_for_toplevel(state, tid);
        ssd::cleanup_toplevel(state, tid);
        super::foreign_toplevel::on_toplevel_closed(state, tid);
        let was_focused = state.shell.focused_toplevel() == Some(tid);
        if let Some(tl) = state.shell.toplevels.get_mut(&tid) {
            tl.mapped = false;
            tl.activated = false;
            tl.placed = false;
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
    layout::clamp_all_floating_windows(state);
    let tids: Vec<ToplevelId> = state.shell.toplevel_order.clone();
    let focused = state.shell.focused_toplevel();
    for tid in tids {
        let initial_sent = state
            .shell
            .toplevels
            .get(&tid)
            .and_then(|t| state.shell.xdg_surfaces.get(&t.xdg_surface_id))
            .is_some_and(|x| x.initial_configure_sent);
        if initial_sent {
            wm::send_toplevel_configure(state, tid, focused == Some(tid), None, false, None);
        }
    }
}

pub fn focus_toplevel(state: &mut CompositorState, target: ToplevelId) {
    if !state.shell.toplevels.contains_key(&target) {
        return;
    }
    let target = wm::resolve_modal_focus_target(state, target);
    if let Some(tl) = state.shell.toplevels.get_mut(&target) {
        tl.minimized = false;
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
            wm::send_toplevel_configure(state, tid, should_activate, None, false, None);
            super::foreign_toplevel::on_toplevel_state_changed(state, tid);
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
    if mapped.is_empty() {
        return;
    }
    if mapped.len() == 1 {
        let only = mapped[0];
        if state
            .shell
            .toplevels
            .get(&only)
            .is_some_and(|t| t.minimized)
        {
            focus_toplevel(state, only);
        }
        return;
    }
    if let Some(current) = state.shell.focused_toplevel() {
        state.shell.toplevel_order.retain(|id| *id != current);
        state.shell.toplevel_order.insert(0, current);
    }
    let next = state
        .shell
        .toplevel_order
        .iter()
        .rev()
        .copied()
        .find(|id| state.shell.toplevels.get(id).is_some_and(|t| t.mapped));
    if let Some(target) = next {
        focus_toplevel(state, target);
    }
}

pub fn close_toplevel(state: &CompositorState, tid: ToplevelId) {
    if let Some(tl) = state.shell.toplevels.get(&tid)
        && tl.resource.is_alive()
    {
        tl.resource.close();
    }
}

pub fn close_focused(state: &mut CompositorState) {
    if let Some(tid) = state.shell.focused_toplevel() {
        close_toplevel(state, tid);
    }
}

pub fn surface_root_toplevel(state: &CompositorState, mut sid: SurfaceId) -> Option<ToplevelId> {
    for _ in 0..16 {
        let role = state.surfaces.get(&sid)?.role;
        match role {
            SurfaceRole::Toplevel(tid) => return Some(tid),
            SurfaceRole::Subsurface(sub_id) => sid = state.subsurfaces.get(&sub_id)?.parent_id,
            SurfaceRole::Popup(pid) => sid = state.shell.popups.get(&pid)?.parent_surface_id?,
            _ => return None,
        }
    }
    None
}

pub fn focus_surface_root_toplevel(state: &mut CompositorState, mut sid: SurfaceId) {
    for _ in 0..16 {
        let Some(role) = state.surfaces.get(&sid).map(|s| s.role) else {
            return;
        };
        match role {
            SurfaceRole::Toplevel(tid) => {
                focus_toplevel(state, tid);
                return;
            }
            SurfaceRole::Subsurface(sub_id) => {
                if let Some(sub) = state.subsurfaces.get(&sub_id) {
                    sid = sub.parent_id;
                } else {
                    return;
                }
            }
            SurfaceRole::Popup(pid) => {
                if let Some(p) = state.shell.popups.get(&pid)
                    && let Some(ps) = p.parent_surface_id
                {
                    sid = ps;
                } else {
                    return;
                }
            }
            SurfaceRole::Layer(_) => {
                super::seat::set_keyboard_focus(state, Some(sid));
                return;
            }
            SurfaceRole::None | SurfaceRole::Cursor | SurfaceRole::DragIcon => return,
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
    super::grab::cancel_grab_for_toplevel(state, tid);
    ssd::cleanup_toplevel(state, tid);
    super::foreign_toplevel::on_toplevel_closed(state, tid);
    super::xdg_dialog::remove_toplevel(state, tid);
    let was_focused = state.shell.focused_toplevel() == Some(tid);
    state.shell.toplevels.remove(&tid);
    state.shell.toplevel_order.retain(|id| *id != tid);
    state.shell.decorations.retain(|_, (_, t)| *t != tid);
    for other in state.shell.toplevels.values_mut() {
        if other.parent == Some(tid) {
            other.parent = None;
        }
    }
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
