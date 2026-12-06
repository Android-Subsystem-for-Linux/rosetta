//! Explicit synchronization via standard `wp_linux_drm_syncobj_v1` (v1).

use std::os::fd::{AsFd, OwnedFd};
use std::sync::Arc;

use wayland_protocols::wp::linux_drm_syncobj::v1::server::{
    wp_linux_drm_syncobj_manager_v1::{self, WpLinuxDrmSyncobjManagerV1},
    wp_linux_drm_syncobj_surface_v1::{self, WpLinuxDrmSyncobjSurfaceV1},
    wp_linux_drm_syncobj_timeline_v1::{self, WpLinuxDrmSyncobjTimelineV1},
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, backend::ClientId,
};

use crate::syncobj_registry::TimelineSyncobj;

use super::state::CompositorState;
use super::surface::{SurfaceId, SyncSurfaceId, SyncTimelineId, surface_id};

/// One `(timeline, point)` pair attached to a surface commit as acquire or release sync.
#[derive(Clone)]
pub struct SyncPoint {
    pub timeline: Arc<TimelineSyncobj>,
    pub point: u64,
}

impl SyncPoint {
    pub fn signal_immediate(&self) {
        self.timeline.signal_point(self.point, None);
    }

    pub fn signal_with_fence(&self, fence: Option<OwnedFd>) {
        self.timeline.signal_point(self.point, fence);
    }
}

impl GlobalDispatch<WpLinuxDrmSyncobjManagerV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WpLinuxDrmSyncobjManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WpLinuxDrmSyncobjManagerV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpLinuxDrmSyncobjManagerV1,
        request: wp_linux_drm_syncobj_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_linux_drm_syncobj_manager_v1::Request::GetSurface { id, surface } => {
                let Some(sid) = surface_id(&surface) else {
                    data_init.init(id, SyncSurfaceId(0));
                    return;
                };
                if let Some(s) = state.surfaces.get(&sid)
                    && s.sync_surface.is_some()
                {
                    resource.post_error(
                        wp_linux_drm_syncobj_manager_v1::Error::SurfaceExists,
                        "surface already has wp_linux_drm_syncobj_surface_v1",
                    );
                    data_init.init(id, SyncSurfaceId(0));
                    return;
                }
                let sync_id = SyncSurfaceId(state.alloc_id());
                let obj = data_init.init(id, sync_id);
                if let Some(s) = state.surfaces.get_mut(&sid) {
                    s.sync_surface = Some(obj);
                }
                state.sync_surfaces.insert(sync_id, sid);
            }
            wp_linux_drm_syncobj_manager_v1::Request::ImportTimeline { id, fd } => {
                let Some(timeline) = state.syncobj_registry.lookup_fd(fd.as_fd()) else {
                    resource.post_error(
                        wp_linux_drm_syncobj_manager_v1::Error::InvalidTimeline,
                        "unknown drm_syncobj fd in SyncobjRegistry",
                    );
                    data_init.init(id, SyncTimelineId(0));
                    return;
                };
                let tid = SyncTimelineId(state.alloc_id());
                data_init.init(id, tid);
                state.sync_timelines.insert(tid, timeline);
            }
            wp_linux_drm_syncobj_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<WpLinuxDrmSyncobjTimelineV1, SyncTimelineId> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WpLinuxDrmSyncobjTimelineV1,
        _request: wp_linux_drm_syncobj_timeline_v1::Request,
        _tid: &SyncTimelineId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &WpLinuxDrmSyncobjTimelineV1,
        tid: &SyncTimelineId,
    ) {
        // Removing the Wayland resource ID does not affect any `Arc<TimelineSyncobj>` already
        // captured by pending or in-flight surface commits, matching the protocol specification.
        state.sync_timelines.remove(tid);
    }
}

impl Dispatch<WpLinuxDrmSyncobjSurfaceV1, SyncSurfaceId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpLinuxDrmSyncobjSurfaceV1,
        request: wp_linux_drm_syncobj_surface_v1::Request,
        sync_id: &SyncSurfaceId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let Some(&sid) = state.sync_surfaces.get(sync_id) else {
            return;
        };
        match request {
            wp_linux_drm_syncobj_surface_v1::Request::SetAcquirePoint {
                timeline,
                point_hi,
                point_lo,
            } => {
                let Some(tl) = lookup_timeline(state, &timeline) else {
                    return;
                };
                let point = (u64::from(point_hi) << 32) | u64::from(point_lo);
                if let Some(s) = state.surfaces.get_mut(&sid) {
                    s.pending.acquire_point = Some(SyncPoint {
                        timeline: tl,
                        point,
                    });
                } else {
                    resource.post_error(
                        wp_linux_drm_syncobj_surface_v1::Error::NoSurface,
                        "associated wl_surface was destroyed",
                    );
                }
            }
            wp_linux_drm_syncobj_surface_v1::Request::SetReleasePoint {
                timeline,
                point_hi,
                point_lo,
            } => {
                let Some(tl) = lookup_timeline(state, &timeline) else {
                    return;
                };
                let point = (u64::from(point_hi) << 32) | u64::from(point_lo);
                if let Some(s) = state.surfaces.get_mut(&sid) {
                    s.pending.release_point = Some(SyncPoint {
                        timeline: tl,
                        point,
                    });
                } else {
                    resource.post_error(
                        wp_linux_drm_syncobj_surface_v1::Error::NoSurface,
                        "associated wl_surface was destroyed",
                    );
                }
            }
            wp_linux_drm_syncobj_surface_v1::Request::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &WpLinuxDrmSyncobjSurfaceV1,
        sync_id: &SyncSurfaceId,
    ) {
        if let Some(sid) = state.sync_surfaces.remove(sync_id)
            && let Some(s) = state.surfaces.get_mut(&sid)
        {
            s.sync_surface = None;
            s.pending.acquire_point = None;
            s.pending.release_point = None;
        }
    }
}

fn lookup_timeline(
    state: &CompositorState,
    resource: &WpLinuxDrmSyncobjTimelineV1,
) -> Option<Arc<TimelineSyncobj>> {
    let tid = resource.data::<SyncTimelineId>()?;
    state.sync_timelines.get(tid).map(Arc::clone)
}

pub fn validate_commit_sync(
    state: &CompositorState,
    sid: SurfaceId,
) -> Result<
    (),
    (
        WpLinuxDrmSyncobjSurfaceV1,
        wp_linux_drm_syncobj_surface_v1::Error,
        &'static str,
    ),
> {
    let Some(surf) = state.surfaces.get(&sid) else {
        return Ok(());
    };
    let Some(sync_obj) = surf.sync_surface.as_ref().filter(|r| r.is_alive()) else {
        return Ok(());
    };
    let attached_bid = surf.pending.buffer.flatten();
    let has_acquire = surf.pending.acquire_point.is_some();
    let has_release = surf.pending.release_point.is_some();

    let Some(bid) = attached_bid else {
        if has_acquire || has_release {
            return Err((
                sync_obj.clone(),
                wp_linux_drm_syncobj_surface_v1::Error::NoBuffer,
                "syncobj acquire/release point set without attaching a non-null buffer",
            ));
        }
        return Ok(());
    };

    if let Some(buf) = state.buffers.buffers.get(&bid)
        && !matches!(buf.kind, super::buffer::BufferKind::Dmabuf { .. })
    {
        return Err((
            sync_obj.clone(),
            wp_linux_drm_syncobj_surface_v1::Error::UnsupportedBuffer,
            "wp_linux_drm_syncobj_v1 requires a linux-dmabuf buffer",
        ));
    }

    let Some(acq) = surf.pending.acquire_point.as_ref() else {
        return Err((
            sync_obj.clone(),
            wp_linux_drm_syncobj_surface_v1::Error::NoAcquirePoint,
            "buffer committed with wp_linux_drm_syncobj_surface_v1 without acquire point",
        ));
    };
    let Some(rel) = surf.pending.release_point.as_ref() else {
        return Err((
            sync_obj.clone(),
            wp_linux_drm_syncobj_surface_v1::Error::NoReleasePoint,
            "buffer committed with wp_linux_drm_syncobj_surface_v1 without release point",
        ));
    };
    if acq.timeline.id() == rel.timeline.id() && acq.point >= rel.point {
        return Err((
            sync_obj.clone(),
            wp_linux_drm_syncobj_surface_v1::Error::ConflictingPoints,
            "acquire point must be strictly less than release point on the same timeline",
        ));
    }
    Ok(())
}
