//! Pointer routing, cursor modes, `wp_cursor_shape_manager_v1`,
//! `zwp_relative_pointer_manager_v1`, and `zwp_pointer_constraints_v1`.

use wayland_protocols::wp::cursor_shape::v1::server::{
    wp_cursor_shape_device_v1::{self, WpCursorShapeDeviceV1},
    wp_cursor_shape_manager_v1::{self, WpCursorShapeManagerV1},
};
use wayland_protocols::wp::pointer_constraints::zv1::server::{
    zwp_confined_pointer_v1::{self, ZwpConfinedPointerV1},
    zwp_locked_pointer_v1::{self, ZwpLockedPointerV1},
    zwp_pointer_constraints_v1::{self, ZwpPointerConstraintsV1},
};
use wayland_protocols::wp::relative_pointer::zv1::server::{
    zwp_relative_pointer_manager_v1::{self, ZwpRelativePointerManagerV1},
    zwp_relative_pointer_v1::{self, ZwpRelativePointerV1},
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    backend::ClientId,
    protocol::wl_pointer::{self, Axis, AxisSource, ButtonState, WlPointer},
};

use super::grab::{self, GrabSource};
use super::input_decode::{BTN_LEFT, BTN_RIGHT};
use super::layout::{self, HitResult};
use super::seat::{CursorMode, LockedPointerData, LockedPointerId};
use super::shell::{focus_surface_root_toplevel, surface_root_toplevel};
use super::ssd;
use super::state::CompositorState;
use super::surface::{SurfaceId, SurfaceRole, surface_id};

pub(super) fn update_pointer_focus_and_motion(state: &mut CompositorState, time_ms: u32) {
    if grab::handle_pointer_motion(state) {
        return;
    }
    if super::dnd::is_dragging(state) {
        super::dnd::handle_drag_motion(state, time_ms);
        return;
    }
    let detailed = layout::hit_test_detailed(state, state.seat.pointer_x, state.seat.pointer_y);
    let ssd_hit = match detailed {
        Some(HitResult::Ssd(tid, part)) => Some((tid, part)),
        _ => None,
    };
    ssd::update_hover(state, ssd_hit);
    let hit = match detailed {
        Some(HitResult::Surface(sid, lx, ly)) => Some((sid, lx, ly)),
        _ => None,
    };
    let next_sid = hit.map(|(sid, _, _)| sid);
    if state.seat.pointer_focus != next_sid {
        let old_sid = state.seat.pointer_focus.take();
        if let Some(old) = old_sid {
            send_pointer_leave(state, old);
        }
        state.seat.pointer_focus = next_sid;
        if let Some((sid, lx, ly)) = hit {
            send_pointer_enter(state, sid, lx, ly);
        } else {
            state.seat.cursor_mode = CursorMode::DefaultArrow;
        }
    } else if let Some((sid, lx, ly)) = hit {
        send_pointer_motion(state, sid, lx, ly, time_ms);
    }
}

fn send_pointer_enter(state: &mut CompositorState, sid: SurfaceId, lx: f64, ly: f64) {
    let Some((cid, surf_res)) = state
        .surfaces
        .get(&sid)
        .map(|s| (s.client_id.clone(), s.resource.clone()))
    else {
        return;
    };
    let serial = state.next_serial();
    for p in &state.seat.pointers {
        if p.is_alive() && p.client().is_some_and(|c| c.id() == cid) {
            p.enter(serial, &surf_res, lx, ly);
            if p.version() >= 5 {
                p.frame();
            }
        }
    }
    maybe_activate_pointer_lock(state, sid);
}

pub(super) fn send_pointer_leave_for_drag(state: &mut CompositorState, sid: SurfaceId) {
    send_pointer_leave(state, sid);
}

fn send_pointer_leave(state: &mut CompositorState, sid: SurfaceId) {
    deactivate_pointer_lock_for_surface(state, sid);
    let Some((cid, surf_res)) = state
        .surfaces
        .get(&sid)
        .map(|s| (s.client_id.clone(), s.resource.clone()))
    else {
        return;
    };
    let serial = state.next_serial();
    for p in &state.seat.pointers {
        if p.is_alive() && p.client().is_some_and(|c| c.id() == cid) {
            p.leave(serial, &surf_res);
            if p.version() >= 5 {
                p.frame();
            }
        }
    }
}

fn send_pointer_motion(state: &CompositorState, sid: SurfaceId, lx: f64, ly: f64, time_ms: u32) {
    let Some(cid) = state.surfaces.get(&sid).map(|s| s.client_id.clone()) else {
        return;
    };
    for p in &state.seat.pointers {
        if p.is_alive() && p.client().is_some_and(|c| c.id() == cid) {
            p.motion(time_ms, lx, ly);
            if p.version() >= 5 {
                p.frame();
            }
        }
    }
}

pub(super) fn send_relative_motion(state: &CompositorState, dx: f64, dy: f64, time_ms: u32) {
    let Some(sid) = state.seat.pointer_focus.or(state.seat.keyboard_focus) else {
        return;
    };
    let Some(cid) = state.surfaces.get(&sid).map(|s| s.client_id.clone()) else {
        return;
    };
    let utime = u64::from(time_ms).saturating_mul(1_000);
    let hi = (utime >> 32) as u32;
    let lo = (utime & 0xffff_ffff) as u32;
    for rp in &state.seat.rel_pointers {
        if rp.is_alive() && rp.client().is_some_and(|c| c.id() == cid) {
            rp.relative_motion(hi, lo, dx, dy, dx, dy);
        }
    }
}

pub(super) fn handle_pointer_button(
    state: &mut CompositorState,
    button: u32,
    pressed: bool,
    time_ms: u32,
) {
    if grab::handle_pointer_button(state, button, pressed, time_ms) {
        return;
    }
    if super::dnd::is_dragging(state) {
        if !pressed {
            super::dnd::handle_drag_drop(state);
            update_pointer_focus_and_motion(state, time_ms);
        }
        return;
    }
    if !state.seat.is_pointer_locked() {
        update_pointer_focus_and_motion(state, time_ms);
        let ssd_hit =
            match layout::hit_test_detailed(state, state.seat.pointer_x, state.seat.pointer_y) {
                Some(HitResult::Ssd(tid, part)) => Some((tid, part)),
                _ => None,
            };
        if ssd::handle_pointer_button(state, ssd_hit, button, pressed, time_ms) {
            return;
        }
    }
    let Some(sid) = state.seat.pointer_focus else {
        return;
    };
    if pressed {
        focus_surface_root_toplevel(state, sid);
        if state.seat.alt_held()
            && !state.seat.is_pointer_locked()
            && let Some(tid) = surface_root_toplevel(state, sid)
        {
            let (px, py) = (state.seat.pointer_x, state.seat.pointer_y);
            if button == BTN_LEFT {
                grab::start_move(state, tid, GrabSource::Pointer { button }, px, py);
                return;
            }
            if button == BTN_RIGHT {
                let edges = grab::quadrant_resize_edges(state, tid, px, py);
                grab::start_resize(state, tid, GrabSource::Pointer { button }, edges, px, py);
                return;
            }
        }
    }
    let Some(cid) = state.surfaces.get(&sid).map(|s| s.client_id.clone()) else {
        return;
    };
    let serial = state.next_serial();
    if pressed {
        state.seat.last_press = Some((
            serial,
            GrabSource::Pointer { button },
            state.seat.pointer_x,
            state.seat.pointer_y,
        ));
    }
    let btn_state = if pressed {
        ButtonState::Pressed
    } else {
        ButtonState::Released
    };
    for p in &state.seat.pointers {
        if p.is_alive() && p.client().is_some_and(|c| c.id() == cid) {
            p.button(serial, time_ms, button, btn_state);
            if p.version() >= 5 {
                p.frame();
            }
        }
    }
}

pub(super) fn handle_pointer_scroll(
    state: &mut CompositorState,
    v_120: i32,
    h_120: i32,
    time_ms: u32,
) {
    let Some(sid) = state.seat.pointer_focus else {
        return;
    };
    let Some(cid) = state.surfaces.get(&sid).map(|s| s.client_id.clone()) else {
        return;
    };
    for p in &state.seat.pointers {
        if !p.is_alive() || !p.client().is_some_and(|c| c.id() == cid) {
            continue;
        }
        if p.version() >= 5 {
            p.axis_source(AxisSource::Wheel);
        }
        if v_120 != 0 {
            if p.version() >= 8 {
                p.axis_value120(Axis::VerticalScroll, v_120);
            } else if p.version() >= 5 && v_120.abs() >= 120 {
                p.axis_discrete(Axis::VerticalScroll, v_120 / 120);
            }
            p.axis(
                time_ms,
                Axis::VerticalScroll,
                f64::from(v_120) / 120.0 * 15.0,
            );
        }
        if h_120 != 0 {
            if p.version() >= 8 {
                p.axis_value120(Axis::HorizontalScroll, h_120);
            } else if p.version() >= 5 && h_120.abs() >= 120 {
                p.axis_discrete(Axis::HorizontalScroll, h_120 / 120);
            }
            p.axis(
                time_ms,
                Axis::HorizontalScroll,
                f64::from(h_120) / 120.0 * 15.0,
            );
        }
        if p.version() >= 5 {
            p.frame();
        }
    }
}

fn maybe_activate_pointer_lock(state: &mut CompositorState, sid: SurfaceId) {
    if state.seat.active_lock.is_some() {
        return;
    }
    let found = state
        .seat
        .locked_pointers
        .iter()
        .find_map(|(&id, lp)| (lp.surface_id == sid && lp.resource.is_alive()).then_some(id));
    if let Some(lid) = found {
        state.seat.active_lock = Some(lid);
        if let Some(lp) = state.seat.locked_pointers.get_mut(&lid) {
            lp.active = true;
            lp.resource.locked();
        }
        state.events.on_pointer_lock(true);
        state.mark_scene_dirty();
    }
}

pub(super) fn deactivate_pointer_lock_for_surface(state: &mut CompositorState, sid: SurfaceId) {
    let Some(lid) = state.seat.active_lock else {
        return;
    };
    let matches = state
        .seat
        .locked_pointers
        .get(&lid)
        .is_some_and(|lp| lp.surface_id == sid);
    if matches {
        release_active_pointer_lock(state);
    }
}

fn release_active_pointer_lock(state: &mut CompositorState) {
    if let Some(lid) = state.seat.active_lock.take() {
        if let Some(lp) = state.seat.locked_pointers.get_mut(&lid) {
            lp.active = false;
            if lp.resource.is_alive() {
                lp.resource.unlocked();
            }
        }
        state.events.on_pointer_lock(false);
        state.mark_scene_dirty();
    }
}

impl Dispatch<WlPointer, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WlPointer,
        request: wl_pointer::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let wl_pointer::Request::SetCursor {
            surface,
            hotspot_x,
            hotspot_y,
            ..
        } = request
        {
            state.seat.cursor_mode = match surface.and_then(|s| surface_id(&s)) {
                None => CursorMode::Hidden,
                Some(sid) => {
                    if let Some(s) = state.surfaces.get_mut(&sid) {
                        s.role = SurfaceRole::Cursor;
                    }
                    CursorMode::Surface {
                        surface_id: sid,
                        hotspot_x,
                        hotspot_y,
                    }
                }
            };
            state.mark_scene_dirty();
        }
    }

    fn destroyed(state: &mut Self, _client: ClientId, resource: &WlPointer, _data: &()) {
        state.seat.pointers.retain(|p| p != resource);
    }
}

impl GlobalDispatch<WpCursorShapeManagerV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WpCursorShapeManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WpCursorShapeManagerV1, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WpCursorShapeManagerV1,
        request: wp_cursor_shape_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_cursor_shape_manager_v1::Request::GetPointer {
                cursor_shape_device,
                ..
            }
            | wp_cursor_shape_manager_v1::Request::GetTabletToolV2 {
                cursor_shape_device,
                ..
            } => {
                data_init.init(cursor_shape_device, ());
            }
            _ => {}
        }
    }
}

impl Dispatch<WpCursorShapeDeviceV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WpCursorShapeDeviceV1,
        request: wp_cursor_shape_device_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let wp_cursor_shape_device_v1::Request::SetShape { .. } = request {
            state.seat.cursor_mode = CursorMode::DefaultArrow;
            state.mark_scene_dirty();
        }
    }
}

impl GlobalDispatch<ZwpRelativePointerManagerV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwpRelativePointerManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwpRelativePointerManagerV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwpRelativePointerManagerV1,
        request: zwp_relative_pointer_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwp_relative_pointer_manager_v1::Request::GetRelativePointer { id, .. } = request {
            let rp = data_init.init(id, ());
            state.seat.rel_pointers.push(rp);
        }
    }
}

impl Dispatch<ZwpRelativePointerV1, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZwpRelativePointerV1,
        _request: zwp_relative_pointer_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(state: &mut Self, _client: ClientId, resource: &ZwpRelativePointerV1, _data: &()) {
        state.seat.rel_pointers.retain(|r| r != resource);
    }
}

impl GlobalDispatch<ZwpPointerConstraintsV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwpPointerConstraintsV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwpPointerConstraintsV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &ZwpPointerConstraintsV1,
        request: zwp_pointer_constraints_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwp_pointer_constraints_v1::Request::LockPointer { id, surface, .. } => {
                let lid = LockedPointerId(state.alloc_id());
                let res = data_init.init(id, lid);
                if let Some(sid) = surface_id(&surface) {
                    state.seat.locked_pointers.insert(
                        lid,
                        LockedPointerData {
                            client_id: client.id(),
                            surface_id: sid,
                            resource: res,
                            active: false,
                        },
                    );
                    if state.seat.pointer_focus == Some(sid)
                        || state.seat.keyboard_focus == Some(sid)
                    {
                        maybe_activate_pointer_lock(state, sid);
                    }
                }
            }
            zwp_pointer_constraints_v1::Request::ConfinePointer { id, .. } => {
                data_init.init(id, ());
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpLockedPointerV1, LockedPointerId> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZwpLockedPointerV1,
        _request: zwp_locked_pointer_v1::Request,
        _data: &LockedPointerId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &ZwpLockedPointerV1,
        lid: &LockedPointerId,
    ) {
        let was_active = state.seat.active_lock == Some(*lid);
        state.seat.locked_pointers.remove(lid);
        if was_active {
            state.seat.active_lock = None;
            state.events.on_pointer_lock(false);
            state.mark_scene_dirty();
        }
    }
}

impl Dispatch<ZwpConfinedPointerV1, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZwpConfinedPointerV1,
        _request: zwp_confined_pointer_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}
