//! `zwlr_layer_shell_v1` v4 layout calculation and protocol dispatch.

use wayland_protocols_wlr::layer_shell::v1::server::{
    zwlr_layer_shell_v1::{self, Layer, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{
        self, Anchor as LayerAnchor, KeyboardInteractivity, ZwlrLayerSurfaceV1,
    },
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, backend::ClientId,
};

use super::shell::{
    LayerSurfaceData, LayerSurfaceId, notify_active_windows, reconfigure_all_toplevels,
};
use super::state::CompositorState;
use super::surface::{IRect, SurfaceRole, surface_id};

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
        if ls.exclusive_zone <= 0
            || !state
                .surfaces
                .get(&ls.surface_id)
                .is_some_and(|s| s.is_mapped())
        {
            continue;
        }
        let a = ls.anchor;
        if a.contains(LayerAnchor::Top) && !a.contains(LayerAnchor::Bottom) {
            top = top.saturating_add(ls.exclusive_zone.saturating_add(ls.margin_top));
        } else if a.contains(LayerAnchor::Bottom) && !a.contains(LayerAnchor::Top) {
            bottom = bottom.saturating_sub(ls.exclusive_zone.saturating_add(ls.margin_bottom));
        } else if a.contains(LayerAnchor::Left) && !a.contains(LayerAnchor::Right) {
            left = left.saturating_add(ls.exclusive_zone.saturating_add(ls.margin_left));
        } else if a.contains(LayerAnchor::Right) && !a.contains(LayerAnchor::Left) {
            right = right.saturating_sub(ls.exclusive_zone.saturating_add(ls.margin_right));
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
    let (buf_w, buf_h) = state
        .surfaces
        .get(&ls.surface_id)
        .and_then(|s| s.logical_size())
        .unwrap_or((ls.configured_w.max(1), ls.configured_h.max(1)));
    let a = ls.anchor;
    let w = if a.contains(LayerAnchor::Left) && a.contains(LayerAnchor::Right) {
        (out_w - ls.margin_left - ls.margin_right).max(1)
    } else if ls.desired_w > 0 {
        ls.desired_w as i32
    } else {
        buf_w
    };
    let h = if a.contains(LayerAnchor::Top) && a.contains(LayerAnchor::Bottom) {
        (out_h - ls.margin_top - ls.margin_bottom).max(1)
    } else if ls.desired_h > 0 {
        ls.desired_h as i32
    } else {
        buf_h
    };
    let x = if a.contains(LayerAnchor::Left) {
        ls.margin_left
    } else if a.contains(LayerAnchor::Right) {
        out_w - ls.margin_right - w
    } else {
        (out_w - w) / 2
    };
    let y = if a.contains(LayerAnchor::Top) {
        ls.margin_top
    } else if a.contains(LayerAnchor::Bottom) {
        out_h - ls.margin_bottom - h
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

pub fn send_layer_configure(state: &mut CompositorState, lid: LayerSurfaceId) {
    let r = layer_surface_rect(state, lid);
    let serial = state.next_serial();
    if let Some(ls) = state.shell.layer_surfaces.get_mut(&lid) {
        ls.initial_configure_sent = true;
        ls.configured_w = r.width;
        ls.configured_h = r.height;
        if ls.resource.is_alive() {
            ls.resource
                .configure(serial, r.width as u32, r.height as u32);
        }
    }
}

impl GlobalDispatch<ZwlrLayerShellV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrLayerShellV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwlrLayerShellV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwlrLayerShellV1,
        request: zwlr_layer_shell_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwlr_layer_shell_v1::Request::GetLayerSurface {
            id, surface, layer, ..
        } = request
        {
            let lid = LayerSurfaceId(state.alloc_id());
            let res = data_init.init(id, lid);
            let Some(sid) = surface_id(&surface) else {
                return;
            };
            if let Some(s) = state.surfaces.get_mut(&sid) {
                s.role = SurfaceRole::Layer(lid);
            }
            state.shell.layer_surfaces.insert(
                lid,
                LayerSurfaceData {
                    id: lid,
                    surface_id: sid,
                    resource: res,
                    layer: layer.into_result().unwrap_or(Layer::Top),
                    anchor: LayerAnchor::empty(),
                    desired_w: 0,
                    desired_h: 0,
                    exclusive_zone: 0,
                    margin_top: 0,
                    margin_right: 0,
                    margin_bottom: 0,
                    margin_left: 0,
                    keyboard_interactivity: KeyboardInteractivity::None,
                    initial_configure_sent: false,
                    configured_w: state.output.config.logical_width(),
                    configured_h: state.output.config.logical_height(),
                },
            );
            state.shell.layer_order.push(lid);
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, LayerSurfaceId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwlrLayerSurfaceV1,
        request: zwlr_layer_surface_v1::Request,
        lid: &LayerSurfaceId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let Some(ls) = state.shell.layer_surfaces.get_mut(lid) else {
            return;
        };
        match request {
            zwlr_layer_surface_v1::Request::SetSize { width, height } => {
                ls.desired_w = width;
                ls.desired_h = height;
            }
            zwlr_layer_surface_v1::Request::SetAnchor { anchor } => {
                if let Ok(a) = anchor.into_result() {
                    ls.anchor = a;
                }
            }
            zwlr_layer_surface_v1::Request::SetExclusiveZone { zone } => {
                ls.exclusive_zone = zone;
            }
            zwlr_layer_surface_v1::Request::SetMargin {
                top,
                right,
                bottom,
                left,
            } => {
                ls.margin_top = top;
                ls.margin_right = right;
                ls.margin_bottom = bottom;
                ls.margin_left = left;
            }
            zwlr_layer_surface_v1::Request::SetKeyboardInteractivity {
                keyboard_interactivity,
            } => {
                if let Ok(ki) = keyboard_interactivity.into_result() {
                    ls.keyboard_interactivity = ki;
                }
            }
            zwlr_layer_surface_v1::Request::SetLayer { layer } => {
                if let Ok(l) = layer.into_result() {
                    ls.layer = l;
                }
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &ZwlrLayerSurfaceV1,
        lid: &LayerSurfaceId,
    ) {
        state.shell.layer_surfaces.remove(lid);
        state.shell.layer_order.retain(|id| id != lid);
        reconfigure_all_toplevels(state);
        notify_active_windows(state);
        state.mark_scene_dirty();
    }
}
