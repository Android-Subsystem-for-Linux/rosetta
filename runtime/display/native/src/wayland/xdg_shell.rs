//! `xdg_wm_base` v6 (`xdg_surface`, `xdg_toplevel`, `xdg_popup`, `xdg_positioner`)
//! protocol dispatch.

use std::collections::VecDeque;

use wayland_protocols::xdg::shell::server::{
    xdg_popup::{self, XdgPopup},
    xdg_positioner::{self, Anchor as PosAnchor, Gravity as PosGravity, XdgPositioner},
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, backend::ClientId,
};

use super::grab;
use super::layout::xdg_geometry_origin;
use super::shell::{
    PopupData, PopupId, PositionerData, PositionerId, ToplevelData, ToplevelId, XdgSurfaceData,
    XdgSurfaceId, remove_toplevel, send_popup_configure,
};
use super::state::CompositorState;
use super::surface::{IRect, SurfaceRole, surface_id};
use super::wm::{self, DecorationState, WindowMode};

fn compute_popup_rect(
    pos: PositionerData,
    out_w: i32,
    out_h: i32,
    parent_origin: (i32, i32),
) -> (i32, i32, i32, i32) {
    let w = pos.width.max(1);
    let h = pos.height.max(1);
    let ar = pos.anchor_rect;
    let ax = match pos.anchor {
        a if a == PosAnchor::Left as u32
            || a == PosAnchor::TopLeft as u32
            || a == PosAnchor::BottomLeft as u32 =>
        {
            ar.x
        }
        a if a == PosAnchor::Right as u32
            || a == PosAnchor::TopRight as u32
            || a == PosAnchor::BottomRight as u32 =>
        {
            ar.x + ar.width
        }
        _ => ar.x + ar.width / 2,
    };
    let ay = match pos.anchor {
        a if a == PosAnchor::Top as u32
            || a == PosAnchor::TopLeft as u32
            || a == PosAnchor::TopRight as u32 =>
        {
            ar.y
        }
        a if a == PosAnchor::Bottom as u32
            || a == PosAnchor::BottomLeft as u32
            || a == PosAnchor::BottomRight as u32 =>
        {
            ar.y + ar.height
        }
        _ => ar.y + ar.height / 2,
    };
    let mut rx = match pos.gravity {
        g if g == PosGravity::Left as u32
            || g == PosGravity::TopLeft as u32
            || g == PosGravity::BottomLeft as u32 =>
        {
            ax - w
        }
        g if g == PosGravity::Right as u32
            || g == PosGravity::TopRight as u32
            || g == PosGravity::BottomRight as u32 =>
        {
            ax
        }
        _ => ax - w / 2,
    } + pos.offset_x;
    let mut ry = match pos.gravity {
        g if g == PosGravity::Top as u32
            || g == PosGravity::TopLeft as u32
            || g == PosGravity::TopRight as u32 =>
        {
            ay - h
        }
        g if g == PosGravity::Bottom as u32
            || g == PosGravity::BottomLeft as u32
            || g == PosGravity::BottomRight as u32 =>
        {
            ay
        }
        _ => ay - h / 2,
    } + pos.offset_y;

    let abs_x = (parent_origin.0 + rx).clamp(0, (out_w - w).max(0));
    let abs_y = (parent_origin.1 + ry).clamp(0, (out_h - h).max(0));
    rx = abs_x - parent_origin.0;
    ry = abs_y - parent_origin.1;
    (rx, ry, w, h)
}

// ---------------------------------------------------------------------------
// Dispatch implementations
// ---------------------------------------------------------------------------

impl GlobalDispatch<XdgWmBase, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<XdgWmBase>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<XdgWmBase, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &XdgWmBase,
        request: xdg_wm_base::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_wm_base::Request::CreatePositioner { id } => {
                let pid = PositionerId(state.alloc_id());
                data_init.init(id, pid);
                state
                    .shell
                    .positioners
                    .insert(pid, PositionerData::default());
            }
            xdg_wm_base::Request::GetXdgSurface { id, surface } => {
                let xid = XdgSurfaceId(state.alloc_id());
                let res = data_init.init(id, xid);
                if let Some(sid) = surface_id(&surface) {
                    state.shell.xdg_surfaces.insert(
                        xid,
                        XdgSurfaceData {
                            surface_id: sid,
                            resource: res,
                            initial_configure_sent: false,
                            pending_geometry: None,
                            geometry: None,
                            last_acked_serial: 0,
                            toplevel_id: None,
                            popup_id: None,
                        },
                    );
                }
            }
            xdg_wm_base::Request::Pong { .. } | xdg_wm_base::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<XdgPositioner, PositionerId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &XdgPositioner,
        request: xdg_positioner::Request,
        pid: &PositionerId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let Some(pos) = state.shell.positioners.get_mut(pid) else {
            return;
        };
        match request {
            xdg_positioner::Request::SetSize { width, height } => {
                pos.width = width;
                pos.height = height;
            }
            xdg_positioner::Request::SetAnchorRect {
                x,
                y,
                width,
                height,
            } => {
                pos.anchor_rect = IRect {
                    x,
                    y,
                    width,
                    height,
                };
            }
            xdg_positioner::Request::SetAnchor { anchor } => pos.anchor = anchor.into(),
            xdg_positioner::Request::SetGravity { gravity } => pos.gravity = gravity.into(),
            xdg_positioner::Request::SetOffset { x, y } => {
                pos.offset_x = x;
                pos.offset_y = y;
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &XdgPositioner,
        pid: &PositionerId,
    ) {
        state.shell.positioners.remove(pid);
    }
}

impl Dispatch<XdgSurface, XdgSurfaceId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &XdgSurface,
        request: xdg_surface::Request,
        xid: &XdgSurfaceId,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_surface::Request::GetToplevel { id } => {
                let tid = ToplevelId(state.alloc_id());
                let res = data_init.init(id, tid);
                let Some(sid) = state.shell.xdg_surfaces.get(xid).map(|x| x.surface_id) else {
                    return;
                };
                if let Some(x) = state.shell.xdg_surfaces.get_mut(xid) {
                    x.toplevel_id = Some(tid);
                }
                if let Some(s) = state.surfaces.get_mut(&sid) {
                    s.role = SurfaceRole::Toplevel(tid);
                }
                state.shell.toplevels.insert(
                    tid,
                    ToplevelData {
                        id: tid,
                        xdg_surface_id: *xid,
                        surface_id: sid,
                        resource: res,
                        mode: WindowMode::Floating,
                        minimized: false,
                        activated: false,
                        mapped: false,
                        title: String::new(),
                        app_id: String::new(),
                        parent: None,
                        min_size: (0, 0),
                        max_size: (0, 0),
                        is_modal: false,
                        decoration: DecorationState::Unbound,
                        pos: (0, 0),
                        placed: false,
                        saved_floating_rect: None,
                        capabilities_sent: false,
                        pending_configures: VecDeque::new(),
                        acked_anchor: None,
                    },
                );
                state.shell.toplevel_order.push(tid);
            }
            xdg_surface::Request::GetPopup {
                id,
                parent,
                positioner,
            } => {
                let pid = PopupId(state.alloc_id());
                let res = data_init.init(id, pid);
                let Some(sid) = state.shell.xdg_surfaces.get(xid).map(|x| x.surface_id) else {
                    return;
                };
                let parent_sid = parent
                    .and_then(|p| p.data::<XdgSurfaceId>().copied())
                    .and_then(|px| state.shell.xdg_surfaces.get(&px))
                    .map(|px| px.surface_id);
                let pos = positioner
                    .data::<PositionerId>()
                    .and_then(|pos_id| state.shell.positioners.get(pos_id))
                    .copied()
                    .unwrap_or_default();
                let parent_origin = parent_sid
                    .map(|ps| xdg_geometry_origin(state, ps))
                    .unwrap_or((0, 0));
                let (rx, ry, w, h) = compute_popup_rect(
                    pos,
                    state.output.config.logical_width(),
                    state.output.config.logical_height(),
                    parent_origin,
                );
                if let Some(x) = state.shell.xdg_surfaces.get_mut(xid) {
                    x.popup_id = Some(pid);
                }
                if let Some(s) = state.surfaces.get_mut(&sid) {
                    s.role = SurfaceRole::Popup(pid);
                }
                state.shell.popups.insert(
                    pid,
                    PopupData {
                        id: pid,
                        xdg_surface_id: *xid,
                        surface_id: sid,
                        parent_surface_id: parent_sid,
                        resource: res,
                        rel_x: rx,
                        rel_y: ry,
                        width: w,
                        height: h,
                    },
                );
                state.shell.popup_order.push(pid);
            }
            xdg_surface::Request::SetWindowGeometry {
                x,
                y,
                width,
                height,
            } => {
                if let Some(xdg) = state.shell.xdg_surfaces.get_mut(xid) {
                    xdg.pending_geometry = Some(IRect {
                        x,
                        y,
                        width,
                        height,
                    });
                }
            }
            xdg_surface::Request::AckConfigure { serial } => {
                wm::on_ack_configure(state, *xid, serial);
            }
            xdg_surface::Request::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _client: ClientId, _resource: &XdgSurface, xid: &XdgSurfaceId) {
        state.shell.xdg_surfaces.remove(xid);
    }
}

impl Dispatch<XdgToplevel, ToplevelId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &XdgToplevel,
        request: xdg_toplevel::Request,
        tid: &ToplevelId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_toplevel::Request::SetTitle { title } => {
                if let Some(tl) = state.shell.toplevels.get_mut(tid)
                    && tl.title != title
                {
                    tl.title = title;
                    super::foreign_toplevel::on_toplevel_title_changed(state, *tid);
                    state.mark_scene_dirty();
                }
            }
            xdg_toplevel::Request::SetAppId { app_id } => {
                if let Some(tl) = state.shell.toplevels.get_mut(tid)
                    && tl.app_id != app_id
                {
                    tl.app_id = app_id;
                    super::foreign_toplevel::on_toplevel_app_id_changed(state, *tid);
                }
            }
            xdg_toplevel::Request::SetParent { parent } => {
                let parent_id = parent
                    .and_then(|p| p.data::<ToplevelId>().copied())
                    .filter(|p| p != tid);
                if let Some(tl) = state.shell.toplevels.get_mut(tid)
                    && tl.parent != parent_id
                {
                    tl.parent = parent_id;
                    super::foreign_toplevel::on_toplevel_parent_changed(state, *tid);
                }
            }
            xdg_toplevel::Request::SetMinSize { width, height } => {
                if let Some(tl) = state.shell.toplevels.get_mut(tid) {
                    tl.min_size = (width.max(0), height.max(0));
                }
            }
            xdg_toplevel::Request::SetMaxSize { width, height } => {
                if let Some(tl) = state.shell.toplevels.get_mut(tid) {
                    tl.max_size = (width.max(0), height.max(0));
                }
            }
            xdg_toplevel::Request::Move { serial, .. } => {
                grab::try_client_move(state, *tid, serial);
            }
            xdg_toplevel::Request::Resize { serial, edges, .. } => {
                let edge_bits: u32 = edges.into();
                grab::try_client_resize(state, *tid, serial, edge_bits);
            }
            xdg_toplevel::Request::SetMaximized => {
                wm::set_window_mode(state, *tid, WindowMode::Maximized);
            }
            xdg_toplevel::Request::UnsetMaximized => {
                if state
                    .shell
                    .toplevels
                    .get(tid)
                    .is_some_and(|t| t.mode == WindowMode::Maximized)
                {
                    wm::set_window_mode(state, *tid, WindowMode::Floating);
                } else {
                    let activated = state.shell.toplevels.get(tid).is_some_and(|t| t.activated);
                    wm::send_toplevel_configure(state, *tid, activated, None, false, None);
                }
            }
            xdg_toplevel::Request::SetFullscreen { .. } => {
                wm::set_window_mode(state, *tid, WindowMode::Fullscreen);
            }
            xdg_toplevel::Request::UnsetFullscreen => {
                if state
                    .shell
                    .toplevels
                    .get(tid)
                    .is_some_and(|t| t.mode == WindowMode::Fullscreen)
                {
                    wm::set_window_mode(state, *tid, WindowMode::Floating);
                } else {
                    let activated = state.shell.toplevels.get(tid).is_some_and(|t| t.activated);
                    wm::send_toplevel_configure(state, *tid, activated, None, false, None);
                }
            }
            xdg_toplevel::Request::SetMinimized => {
                wm::set_minimized(state, *tid, true);
            }
            xdg_toplevel::Request::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _client: ClientId, _resource: &XdgToplevel, tid: &ToplevelId) {
        remove_toplevel(state, *tid);
    }
}

impl Dispatch<XdgPopup, PopupId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &XdgPopup,
        request: xdg_popup::Request,
        pid: &PopupId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let xdg_popup::Request::Reposition { positioner, token } = request {
            let pos = positioner
                .data::<PositionerId>()
                .and_then(|id| state.shell.positioners.get(id))
                .copied()
                .unwrap_or_default();
            let parent_origin = state
                .shell
                .popups
                .get(pid)
                .and_then(|p| p.parent_surface_id)
                .map(|ps| xdg_geometry_origin(state, ps))
                .unwrap_or((0, 0));
            let (rx, ry, w, h) = compute_popup_rect(
                pos,
                state.output.config.logical_width(),
                state.output.config.logical_height(),
                parent_origin,
            );
            if let Some(p) = state.shell.popups.get_mut(pid) {
                p.rel_x = rx;
                p.rel_y = ry;
                p.width = w;
                p.height = h;
                if p.resource.version() >= 3 {
                    p.resource.repositioned(token);
                }
            }
            send_popup_configure(state, *pid);
        }
    }

    fn destroyed(state: &mut Self, _client: ClientId, _resource: &XdgPopup, pid: &PopupId) {
        state.shell.popups.remove(pid);
        state.shell.popup_order.retain(|id| id != pid);
        state.mark_scene_dirty();
    }
}
