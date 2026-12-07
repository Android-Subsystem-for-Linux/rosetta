//! Wayland protocol dispatch for `wp_linux_drm_syncobj_manager_v1`,
//! `wp_linux_drm_syncobj_timeline_v1`, and `wp_linux_drm_syncobj_surface_v1`.

use std::os::fd::AsFd;
use std::sync::{Arc, Mutex};

use smithay::wayland::compositor::{add_pre_commit_hook, with_states};
use smithay::wayland::{Dispatch2, GlobalDispatch2};
use wayland_protocols::wp::linux_drm_syncobj::v1::server::{
    wp_linux_drm_syncobj_manager_v1::{self, WpLinuxDrmSyncobjManagerV1},
    wp_linux_drm_syncobj_surface_v1::{self, WpLinuxDrmSyncobjSurfaceV1},
    wp_linux_drm_syncobj_timeline_v1::{self, WpLinuxDrmSyncobjTimelineV1},
};
use wayland_server::{
    Client, DataInit, DisplayHandle, New, Resource, Weak, backend::ClientId,
    protocol::wl_surface::WlSurface,
};

use crate::syncobj_registry::TimelineSyncobj;

use super::state::CompositorState;
use super::syncobj::{
    SyncPoint, SyncobjCachedState, SyncobjSurfaceData, SyncobjSurfaceMarker,
    syncobj_pre_commit_hook,
};

pub struct SyncobjManagerData;

pub struct SyncobjTimelineUserData(Option<Arc<TimelineSyncobj>>);

pub struct SyncobjSurfaceUserData {
    surface: Option<Weak<WlSurface>>,
}

impl GlobalDispatch2<WpLinuxDrmSyncobjManagerV1, CompositorState> for SyncobjManagerData {
    fn bind(
        &self,
        _state: &mut CompositorState,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WpLinuxDrmSyncobjManagerV1>,
        data_init: &mut DataInit<'_, CompositorState>,
    ) {
        data_init.init(resource, SyncobjManagerData);
    }
}

impl Dispatch2<WpLinuxDrmSyncobjManagerV1, CompositorState> for SyncobjManagerData {
    fn request(
        &self,
        state: &mut CompositorState,
        _client: &Client,
        resource: &WpLinuxDrmSyncobjManagerV1,
        request: wp_linux_drm_syncobj_manager_v1::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, CompositorState>,
    ) {
        match request {
            wp_linux_drm_syncobj_manager_v1::Request::GetSurface { id, surface } => {
                let (initial, already_exists) = with_states(&surface, |states| {
                    let existing = states.data_map.get::<SyncobjSurfaceMarker>();
                    (
                        existing.is_none(),
                        existing.is_some_and(|m| {
                            m.0.lock()
                                .unwrap()
                                .resource
                                .as_ref()
                                .is_some_and(Weak::is_alive)
                        }),
                    )
                });
                if already_exists {
                    resource.post_error(
                        wp_linux_drm_syncobj_manager_v1::Error::SurfaceExists,
                        "surface already has wp_linux_drm_syncobj_surface_v1",
                    );
                    data_init.init(id, SyncobjSurfaceUserData { surface: None });
                    return;
                }
                if initial {
                    add_pre_commit_hook::<CompositorState, _>(&surface, syncobj_pre_commit_hook);
                }
                let obj = data_init.init(
                    id,
                    SyncobjSurfaceUserData {
                        surface: Some(surface.downgrade()),
                    },
                );
                with_states(&surface, |states| {
                    let marker = states.data_map.get_or_insert_threadsafe(|| {
                        SyncobjSurfaceMarker(Mutex::new(SyncobjSurfaceData::default()))
                    });
                    marker.0.lock().unwrap().resource = Some(obj.downgrade());
                });
            }
            wp_linux_drm_syncobj_manager_v1::Request::ImportTimeline { id, fd } => {
                let Some(timeline) = state.syncobj_registry.lookup_fd(fd.as_fd()) else {
                    resource.post_error(
                        wp_linux_drm_syncobj_manager_v1::Error::InvalidTimeline,
                        "unknown drm_syncobj fd in SyncobjRegistry",
                    );
                    data_init.init(id, SyncobjTimelineUserData(None));
                    return;
                };
                data_init.init(id, SyncobjTimelineUserData(Some(timeline)));
            }
            wp_linux_drm_syncobj_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch2<WpLinuxDrmSyncobjTimelineV1, CompositorState> for SyncobjTimelineUserData {
    fn request(
        &self,
        _state: &mut CompositorState,
        _client: &Client,
        _resource: &WpLinuxDrmSyncobjTimelineV1,
        _request: wp_linux_drm_syncobj_timeline_v1::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, CompositorState>,
    ) {
    }
}

impl Dispatch2<WpLinuxDrmSyncobjSurfaceV1, CompositorState> for SyncobjSurfaceUserData {
    fn request(
        &self,
        _state: &mut CompositorState,
        _client: &Client,
        resource: &WpLinuxDrmSyncobjSurfaceV1,
        request: wp_linux_drm_syncobj_surface_v1::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, CompositorState>,
    ) {
        let Some(weak_surface) = self.surface.as_ref() else {
            return;
        };
        match request {
            wp_linux_drm_syncobj_surface_v1::Request::SetAcquirePoint {
                timeline,
                point_hi,
                point_lo,
            } => set_sync_point(resource, weak_surface, &timeline, point_hi, point_lo, true),
            wp_linux_drm_syncobj_surface_v1::Request::SetReleasePoint {
                timeline,
                point_hi,
                point_lo,
            } => set_sync_point(resource, weak_surface, &timeline, point_hi, point_lo, false),
            wp_linux_drm_syncobj_surface_v1::Request::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(
        &self,
        _state: &mut CompositorState,
        _client: ClientId,
        _resource: &WpLinuxDrmSyncobjSurfaceV1,
    ) {
        let Some(Ok(surface)) = self.surface.as_ref().map(Weak::upgrade) else {
            return;
        };
        with_states(&surface, |states| {
            if let Some(marker) = states.data_map.get::<SyncobjSurfaceMarker>() {
                marker.0.lock().unwrap().resource = None;
            }
            if states.cached_state.has::<SyncobjCachedState>() {
                let mut guard = states.cached_state.get::<SyncobjCachedState>();
                guard.pending().acquire_point = None;
                guard.pending().release_point = None;
            }
        });
    }
}

fn set_sync_point(
    resource: &WpLinuxDrmSyncobjSurfaceV1,
    weak_surface: &Weak<WlSurface>,
    timeline: &WpLinuxDrmSyncobjTimelineV1,
    point_hi: u32,
    point_lo: u32,
    is_acquire: bool,
) {
    let Some(tl) = timeline
        .data::<SyncobjTimelineUserData>()
        .and_then(|d| d.0.as_ref().map(Arc::clone))
    else {
        return;
    };
    let Ok(surface) = weak_surface.upgrade() else {
        resource.post_error(
            wp_linux_drm_syncobj_surface_v1::Error::NoSurface,
            "associated wl_surface was destroyed",
        );
        return;
    };
    let sp = SyncPoint {
        timeline: tl,
        point: (u64::from(point_hi) << 32) | u64::from(point_lo),
    };
    with_states(&surface, |states| {
        let mut guard = states.cached_state.get::<SyncobjCachedState>();
        if is_acquire {
            guard.pending().acquire_point = Some(sp);
        } else {
            guard.pending().release_point = Some(sp);
        }
    });
}
