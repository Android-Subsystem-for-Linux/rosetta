//! `wp_tearing_control_manager_v1` / `wp_tearing_control_v1` (not yet in upstream Smithay)
//! and `wp_fifo_v1` barrier clearing hooks over Smithay's managed `FifoBarrierCachedState`.

use std::collections::HashSet;
use std::sync::Mutex;

use smithay::wayland::compositor::{Barrier, Cacheable, CompositorHandler, with_states};
use smithay::wayland::fifo::FifoBarrierCachedState;
use smithay::wayland::{Dispatch2, GlobalDispatch2};
use wayland_protocols::wp::tearing_control::v1::server::{
    wp_tearing_control_manager_v1::{self, WpTearingControlManagerV1},
    wp_tearing_control_v1::{self, PresentationHint, WpTearingControlV1},
};
use wayland_server::{
    Client, DataInit, DisplayHandle, New, Resource, Weak, backend::ClientId,
    protocol::wl_surface::WlSurface,
};

use super::state::CompositorState;

/// Double-buffered async presentation hint stored in Smithay's `MultiCache`.
#[derive(Clone, Copy, Debug, Default)]
pub struct TearingCachedState {
    pub allow_tearing: bool,
}

impl Cacheable for TearingCachedState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        *self
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        *into = self;
    }
}

struct TearingMarker(Mutex<bool>);

pub struct TearingManagerData;

pub struct TearingControlUserData {
    surface: Option<Weak<WlSurface>>,
}

/// One surface's `wp_fifo_v1` barrier bound to a specific submitted presentation frame.
pub type TrackedFifoBarrier = (Weak<WlSurface>, Barrier);

/// Drains all newly-committed `wp_fifo_v1` barriers from live surfaces so they bind to the
/// exact `InFlightFrame` about to be submitted.
pub fn take_surface_fifo_barriers(state: &CompositorState) -> Vec<TrackedFifoBarrier> {
    let mut out = Vec::new();
    for surface in &state.live_surfaces {
        if !surface.is_alive() {
            continue;
        }
        let barrier = with_states(surface, |states| {
            if !states.cached_state.has::<FifoBarrierCachedState>() {
                return None;
            }
            states
                .cached_state
                .get::<FifoBarrierCachedState>()
                .current()
                .barrier
                .take()
        });
        if let Some(b) = barrier {
            out.push((surface.downgrade(), b));
        }
    }
    out
}

/// Signals `barriers` and drains blocked transactions for each affected client.
pub fn signal_fifo_barriers_and_drain(
    state: &mut CompositorState,
    barriers: Vec<TrackedFifoBarrier>,
) {
    if barriers.is_empty() {
        return;
    }
    let mut clients_to_clear: Vec<Client> = Vec::new();
    let mut seen: HashSet<ClientId> = HashSet::new();
    for (weak_surface, barrier) in barriers {
        barrier.signal();
        if let Ok(surface) = weak_surface.upgrade()
            && let Some(client) = surface.client()
            && seen.insert(client.id())
        {
            clients_to_clear.push(client);
        }
    }
    let dh = state.dh.clone();
    for client in clients_to_clear {
        state
            .client_compositor_state(&client)
            .blocker_cleared(state, &dh);
    }
}

/// Signals all pending, in-flight, and surface-attached FIFO barriers (used when hiding output).
pub fn clear_all_fifo_barriers_and_drain(state: &mut CompositorState) {
    let mut all = state.take_all_tracked_fifo_barriers();
    all.extend(take_surface_fifo_barriers(state));
    signal_fifo_barriers_and_drain(state, all);
}

/// Immediately clears any FIFO barrier set on `surface` while the display is invisible so
/// offscreen clients never stall waiting on VSYNC.
pub fn clear_surface_fifo_barrier(state: &mut CompositorState, surface: &WlSurface) {
    let signaled = with_states(surface, |states| {
        if !states.cached_state.has::<FifoBarrierCachedState>() {
            return false;
        }
        let barrier = states
            .cached_state
            .get::<FifoBarrierCachedState>()
            .current()
            .barrier
            .take();
        if let Some(b) = barrier {
            b.signal();
            true
        } else {
            false
        }
    });
    if signaled && let Some(client) = surface.client() {
        let dh = state.dh.clone();
        state
            .client_compositor_state(&client)
            .blocker_cleared(state, &dh);
    }
}

// ---------------------------------------------------------------------------
// Dispatch2: wp_tearing_control_manager_v1 / wp_tearing_control_v1
// ---------------------------------------------------------------------------

impl GlobalDispatch2<WpTearingControlManagerV1, CompositorState> for TearingManagerData {
    fn bind(
        &self,
        _state: &mut CompositorState,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WpTearingControlManagerV1>,
        data_init: &mut DataInit<'_, CompositorState>,
    ) {
        data_init.init(resource, TearingManagerData);
    }
}

impl Dispatch2<WpTearingControlManagerV1, CompositorState> for TearingManagerData {
    fn request(
        &self,
        _state: &mut CompositorState,
        _client: &Client,
        resource: &WpTearingControlManagerV1,
        request: wp_tearing_control_manager_v1::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, CompositorState>,
    ) {
        if let wp_tearing_control_manager_v1::Request::GetTearingControl { id, surface } = request {
            let exists = with_states(&surface, |states| {
                let marker = states
                    .data_map
                    .get_or_insert_threadsafe(|| TearingMarker(Mutex::new(false)));
                let mut guard = marker.0.lock().unwrap();
                if *guard {
                    true
                } else {
                    *guard = true;
                    false
                }
            });
            if exists {
                resource.post_error(
                    wp_tearing_control_manager_v1::Error::TearingControlExists,
                    "surface already has wp_tearing_control_v1",
                );
                data_init.init(id, TearingControlUserData { surface: None });
                return;
            }
            data_init.init(
                id,
                TearingControlUserData {
                    surface: Some(surface.downgrade()),
                },
            );
        }
    }
}

impl Dispatch2<WpTearingControlV1, CompositorState> for TearingControlUserData {
    fn request(
        &self,
        _state: &mut CompositorState,
        _client: &Client,
        _resource: &WpTearingControlV1,
        request: wp_tearing_control_v1::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, CompositorState>,
    ) {
        if let wp_tearing_control_v1::Request::SetPresentationHint { hint } = request
            && let Ok(parsed) = hint.into_result()
            && let Some(Ok(surface)) = self.surface.as_ref().map(Weak::upgrade)
        {
            with_states(&surface, |states| {
                states
                    .cached_state
                    .get::<TearingCachedState>()
                    .pending()
                    .allow_tearing = parsed == PresentationHint::Async;
            });
        }
    }

    fn destroyed(
        &self,
        _state: &mut CompositorState,
        _client: ClientId,
        _resource: &WpTearingControlV1,
    ) {
        let Some(Ok(surface)) = self.surface.as_ref().map(Weak::upgrade) else {
            return;
        };
        with_states(&surface, |states| {
            if let Some(marker) = states.data_map.get::<TearingMarker>() {
                *marker.0.lock().unwrap() = false;
            }
            states
                .cached_state
                .get::<TearingCachedState>()
                .pending()
                .allow_tearing = false;
        });
    }
}
