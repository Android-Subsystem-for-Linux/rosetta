//! `wp_fifo_manager_v1` / `wp_fifo_v1` (VSYNC FIFO presentation barrier) and
//! `wp_tearing_control_manager_v1` / `wp_tearing_control_v1` (async presentation hint).

use std::collections::HashMap;

use wayland_protocols::wp::fifo::v1::server::{
    wp_fifo_manager_v1::{self, WpFifoManagerV1},
    wp_fifo_v1::{self, WpFifoV1},
};
use wayland_protocols::wp::tearing_control::v1::server::{
    wp_tearing_control_manager_v1::{self, WpTearingControlManagerV1},
    wp_tearing_control_v1::{self, PresentationHint, WpTearingControlV1},
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, backend::ClientId,
};

use super::commit::drain_ready_commits;
use super::state::CompositorState;
use super::surface::{SurfaceId, surface_id};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FifoId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TearingControlId(pub u64);

#[derive(Default)]
pub struct PresentationExtState {
    pub fifo_objects: HashMap<FifoId, SurfaceId>,
    pub tearing_objects: HashMap<TearingControlId, SurfaceId>,
}

/// Clears all active FIFO barriers after a frame submission/presentation and drains any
/// commits that were waiting on `wp_fifo_v1.wait_barrier`.
pub fn clear_fifo_barriers_and_drain(state: &mut CompositorState) {
    let blocked: Vec<SurfaceId> = state
        .surfaces
        .values_mut()
        .filter_map(|s| {
            let had_barrier = s.fifo_barrier_pending;
            s.fifo_barrier_pending = false;
            let waiting = s.commit_queue.front().is_some_and(|c| c.wait_fifo_barrier);
            (had_barrier || waiting).then_some(s.id)
        })
        .collect();
    for sid in blocked {
        drain_ready_commits(state, sid);
    }
}

// ---------------------------------------------------------------------------
// wp_fifo_manager_v1 / wp_fifo_v1
// ---------------------------------------------------------------------------

impl GlobalDispatch<WpFifoManagerV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WpFifoManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WpFifoManagerV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpFifoManagerV1,
        request: wp_fifo_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wp_fifo_manager_v1::Request::GetFifo { id, surface } = request {
            let Some(sid) = surface_id(&surface) else {
                data_init.init(id, FifoId(0));
                return;
            };
            if let Some(s) = state.surfaces.get_mut(&sid) {
                if s.has_fifo {
                    resource.post_error(
                        wp_fifo_manager_v1::Error::AlreadyExists,
                        "surface already has wp_fifo_v1",
                    );
                    data_init.init(id, FifoId(0));
                    return;
                }
                s.has_fifo = true;
            }
            let fid = FifoId(state.alloc_id());
            data_init.init(id, fid);
            state.presentation_ext.fifo_objects.insert(fid, sid);
        }
    }
}

impl Dispatch<WpFifoV1, FifoId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpFifoV1,
        request: wp_fifo_v1::Request,
        fid: &FifoId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_fifo_v1::Request::SetBarrier => {
                let Some(&sid) = state.presentation_ext.fifo_objects.get(fid) else {
                    return;
                };
                if let Some(s) = state.surfaces.get_mut(&sid) {
                    s.pending.fifo_set_barrier = true;
                } else {
                    resource.post_error(
                        wp_fifo_v1::Error::SurfaceDestroyed,
                        "wl_surface destroyed before wp_fifo_v1.set_barrier",
                    );
                }
            }
            wp_fifo_v1::Request::WaitBarrier => {
                let Some(&sid) = state.presentation_ext.fifo_objects.get(fid) else {
                    return;
                };
                if let Some(s) = state.surfaces.get_mut(&sid) {
                    s.pending.fifo_wait_barrier = true;
                } else {
                    resource.post_error(
                        wp_fifo_v1::Error::SurfaceDestroyed,
                        "wl_surface destroyed before wp_fifo_v1.wait_barrier",
                    );
                }
            }
            wp_fifo_v1::Request::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _client: ClientId, _resource: &WpFifoV1, fid: &FifoId) {
        if let Some(sid) = state.presentation_ext.fifo_objects.remove(fid)
            && let Some(s) = state.surfaces.get_mut(&sid)
        {
            s.has_fifo = false;
            s.fifo_barrier_pending = false;
            s.pending.fifo_set_barrier = false;
            s.pending.fifo_wait_barrier = false;
        }
    }
}

// ---------------------------------------------------------------------------
// wp_tearing_control_manager_v1 / wp_tearing_control_v1
// ---------------------------------------------------------------------------

impl GlobalDispatch<WpTearingControlManagerV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WpTearingControlManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WpTearingControlManagerV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpTearingControlManagerV1,
        request: wp_tearing_control_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wp_tearing_control_manager_v1::Request::GetTearingControl { id, surface } = request {
            let Some(sid) = surface_id(&surface) else {
                data_init.init(id, TearingControlId(0));
                return;
            };
            if let Some(s) = state.surfaces.get_mut(&sid) {
                if s.has_tearing_control {
                    resource.post_error(
                        wp_tearing_control_manager_v1::Error::TearingControlExists,
                        "surface already has wp_tearing_control_v1",
                    );
                    data_init.init(id, TearingControlId(0));
                    return;
                }
                s.has_tearing_control = true;
            }
            let tid = TearingControlId(state.alloc_id());
            data_init.init(id, tid);
            state.presentation_ext.tearing_objects.insert(tid, sid);
        }
    }
}

impl Dispatch<WpTearingControlV1, TearingControlId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WpTearingControlV1,
        request: wp_tearing_control_v1::Request,
        tid: &TearingControlId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let wp_tearing_control_v1::Request::SetPresentationHint { hint } = request
            && let Ok(parsed) = hint.into_result()
            && let Some(&sid) = state.presentation_ext.tearing_objects.get(tid)
            && let Some(s) = state.surfaces.get_mut(&sid)
        {
            s.pending.allow_tearing = Some(parsed == PresentationHint::Async);
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &WpTearingControlV1,
        tid: &TearingControlId,
    ) {
        if let Some(sid) = state.presentation_ext.tearing_objects.remove(tid)
            && let Some(s) = state.surfaces.get_mut(&sid)
        {
            s.has_tearing_control = false;
            s.pending.allow_tearing = Some(false);
        }
    }
}
