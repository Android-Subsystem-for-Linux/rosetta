//! `zwp_pointer_gestures_v1` v3 (`swipe`, `pinch`, `hold`) and
//! `zwp_idle_inhibit_manager_v1` v1 (keeps Android screen awake for fullscreen video/games).

use std::collections::HashMap;

use wayland_protocols::wp::idle_inhibit::zv1::server::{
    zwp_idle_inhibit_manager_v1::{self, ZwpIdleInhibitManagerV1},
    zwp_idle_inhibitor_v1::{self, ZwpIdleInhibitorV1},
};
use wayland_protocols::wp::pointer_gestures::zv1::server::{
    zwp_pointer_gesture_hold_v1::{self, ZwpPointerGestureHoldV1},
    zwp_pointer_gesture_pinch_v1::{self, ZwpPointerGesturePinchV1},
    zwp_pointer_gesture_swipe_v1::{self, ZwpPointerGestureSwipeV1},
    zwp_pointer_gestures_v1::{self, ZwpPointerGesturesV1},
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, backend::ClientId,
};

use super::state::CompositorState;
use super::surface::{SurfaceId, surface_id};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct IdleInhibitorId(pub u64);

#[derive(Default)]
pub struct GesturesAndIdleState {
    pub swipes: Vec<ZwpPointerGestureSwipeV1>,
    pub pinches: Vec<ZwpPointerGesturePinchV1>,
    pub holds: Vec<ZwpPointerGestureHoldV1>,
    pub idle_inhibitors: HashMap<IdleInhibitorId, SurfaceId>,
    pub last_idle_inhibited: bool,
}

pub fn refresh_idle_inhibit(state: &mut CompositorState) {
    let active = state
        .gestures
        .idle_inhibitors
        .values()
        .any(|sid| state.surfaces.get(sid).is_some_and(|s| s.is_mapped()));
    if active != state.gestures.last_idle_inhibited {
        state.gestures.last_idle_inhibited = active;
        state.events.on_idle_inhibit(active);
    }
}

pub fn on_surface_destroyed(state: &mut CompositorState, sid: SurfaceId) {
    state.gestures.idle_inhibitors.retain(|_, s| *s != sid);
    refresh_idle_inhibit(state);
}

pub fn cleanup_client(state: &mut CompositorState, client_id: &ClientId) {
    state
        .gestures
        .swipes
        .retain(|r| r.client().is_some_and(|c| &c.id() != client_id));
    state
        .gestures
        .pinches
        .retain(|r| r.client().is_some_and(|c| &c.id() != client_id));
    state
        .gestures
        .holds
        .retain(|r| r.client().is_some_and(|c| &c.id() != client_id));
    refresh_idle_inhibit(state);
}

#[allow(dead_code, reason = "used by gesture input forwarding and host tests")]
pub fn send_pinch_begin(state: &mut CompositorState, time_ms: u32, fingers: u32) {
    let Some(sid) = state.seat.pointer_focus.or(state.seat.keyboard_focus) else {
        return;
    };
    let Some((cid, surf)) = state
        .surfaces
        .get(&sid)
        .map(|s| (s.client_id.clone(), s.resource.clone()))
    else {
        return;
    };
    let serial = state.next_serial();
    for p in &state.gestures.pinches {
        if p.is_alive() && p.client().is_some_and(|c| c.id() == cid) {
            p.begin(serial, time_ms, &surf, fingers);
        }
    }
}

#[allow(dead_code, reason = "used by gesture input forwarding and host tests")]
pub fn send_pinch_update(
    state: &CompositorState,
    time_ms: u32,
    dx: f64,
    dy: f64,
    scale: f64,
    rotation: f64,
) {
    let Some(sid) = state.seat.pointer_focus.or(state.seat.keyboard_focus) else {
        return;
    };
    let Some(cid) = state.surfaces.get(&sid).map(|s| s.client_id.clone()) else {
        return;
    };
    for p in &state.gestures.pinches {
        if p.is_alive() && p.client().is_some_and(|c| c.id() == cid) {
            p.update(time_ms, dx, dy, scale, rotation);
        }
    }
}

#[allow(dead_code, reason = "used by gesture input forwarding and host tests")]
pub fn send_pinch_end(state: &mut CompositorState, time_ms: u32, cancelled: bool) {
    let Some(sid) = state.seat.pointer_focus.or(state.seat.keyboard_focus) else {
        return;
    };
    let Some(cid) = state.surfaces.get(&sid).map(|s| s.client_id.clone()) else {
        return;
    };
    let serial = state.next_serial();
    for p in &state.gestures.pinches {
        if p.is_alive() && p.client().is_some_and(|c| c.id() == cid) {
            p.end(serial, time_ms, i32::from(cancelled));
        }
    }
}

// ---------------------------------------------------------------------------
// zwp_pointer_gestures_v1 (v3)
// ---------------------------------------------------------------------------

impl GlobalDispatch<ZwpPointerGesturesV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwpPointerGesturesV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwpPointerGesturesV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwpPointerGesturesV1,
        request: zwp_pointer_gestures_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwp_pointer_gestures_v1::Request::GetSwipeGesture { id, .. } => {
                state.gestures.swipes.push(data_init.init(id, ()));
            }
            zwp_pointer_gestures_v1::Request::GetPinchGesture { id, .. } => {
                state.gestures.pinches.push(data_init.init(id, ()));
            }
            zwp_pointer_gestures_v1::Request::GetHoldGesture { id, .. } => {
                state.gestures.holds.push(data_init.init(id, ()));
            }
            zwp_pointer_gestures_v1::Request::Release => {}
            _ => {}
        }
    }
}

impl Dispatch<ZwpPointerGestureSwipeV1, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZwpPointerGestureSwipeV1,
        _request: zwp_pointer_gesture_swipe_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZwpPointerGestureSwipeV1,
        _data: &(),
    ) {
        state.gestures.swipes.retain(|r| r != resource);
    }
}

impl Dispatch<ZwpPointerGesturePinchV1, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZwpPointerGesturePinchV1,
        _request: zwp_pointer_gesture_pinch_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZwpPointerGesturePinchV1,
        _data: &(),
    ) {
        state.gestures.pinches.retain(|r| r != resource);
    }
}

impl Dispatch<ZwpPointerGestureHoldV1, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZwpPointerGestureHoldV1,
        _request: zwp_pointer_gesture_hold_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZwpPointerGestureHoldV1,
        _data: &(),
    ) {
        state.gestures.holds.retain(|r| r != resource);
    }
}

// ---------------------------------------------------------------------------
// zwp_idle_inhibit_manager_v1 / zwp_idle_inhibitor_v1 (v1)
// ---------------------------------------------------------------------------

impl GlobalDispatch<ZwpIdleInhibitManagerV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwpIdleInhibitManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwpIdleInhibitManagerV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwpIdleInhibitManagerV1,
        request: zwp_idle_inhibit_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwp_idle_inhibit_manager_v1::Request::CreateInhibitor { id, surface } = request {
            let iid = IdleInhibitorId(state.alloc_id());
            data_init.init(id, iid);
            if let Some(sid) = surface_id(&surface) {
                state.gestures.idle_inhibitors.insert(iid, sid);
                refresh_idle_inhibit(state);
            }
        }
    }
}

impl Dispatch<ZwpIdleInhibitorV1, IdleInhibitorId> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZwpIdleInhibitorV1,
        _request: zwp_idle_inhibitor_v1::Request,
        _data: &IdleInhibitorId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &ZwpIdleInhibitorV1,
        iid: &IdleInhibitorId,
    ) {
        if state.gestures.idle_inhibitors.remove(iid).is_some() {
            refresh_idle_inhibit(state);
        }
    }
}
