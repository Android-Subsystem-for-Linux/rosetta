//! Surface extension protocols: `wl_subcompositor`, `wp_viewporter`,
//! `wp_fractional_scale_v1`, and `zwp_linux_explicit_synchronization_v1` v2.

use wayland_protocols::wp::fractional_scale::v1::server::{
    wp_fractional_scale_manager_v1::{self, WpFractionalScaleManagerV1},
    wp_fractional_scale_v1::{self, WpFractionalScaleV1},
};
use wayland_protocols::wp::linux_explicit_synchronization::zv1::server::{
    zwp_linux_buffer_release_v1::{self, ZwpLinuxBufferReleaseV1},
    zwp_linux_explicit_synchronization_v1::{self, ZwpLinuxExplicitSynchronizationV1},
    zwp_linux_surface_synchronization_v1::{self, ZwpLinuxSurfaceSynchronizationV1},
};
use wayland_protocols::wp::viewporter::server::{
    wp_viewport::{self, WpViewport},
    wp_viewporter::{self, WpViewporter},
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    backend::ClientId,
    protocol::{
        wl_subcompositor::{self, WlSubcompositor},
        wl_subsurface::{self, WlSubsurface},
    },
};

use super::state::CompositorState;
use super::surface::{
    FractionalScaleId, SubsurfaceId, SubsurfaceState, SurfaceId, SurfaceRole, SyncSurfaceId,
    ViewportId, surface_id,
};

impl GlobalDispatch<WlSubcompositor, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WlSubcompositor>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WlSubcompositor, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WlSubcompositor,
        request: wl_subcompositor::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wl_subcompositor::Request::GetSubsurface {
            id,
            surface,
            parent,
        } = request
        {
            let sub_id = SubsurfaceId(state.alloc_id());
            data_init.init(id, sub_id);
            let (Some(sid), Some(pid)) = (surface_id(&surface), surface_id(&parent)) else {
                return;
            };
            if let Some(s) = state.surfaces.get_mut(&sid) {
                s.role = SurfaceRole::Subsurface(sub_id);
            }
            if let Some(p) = state.surfaces.get_mut(&pid) {
                p.subsurfaces_above.push(sub_id);
            }
            state.subsurfaces.insert(
                sub_id,
                SubsurfaceState {
                    surface_id: sid,
                    parent_id: pid,
                    x: 0,
                    y: 0,
                    pending_x: 0,
                    pending_y: 0,
                },
            );
        }
    }
}

impl Dispatch<WlSubsurface, SubsurfaceId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WlSubsurface,
        request: wl_subsurface::Request,
        sub_id: &SubsurfaceId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_subsurface::Request::SetPosition { x, y } => {
                if let Some(sub) = state.subsurfaces.get_mut(sub_id) {
                    sub.pending_x = x;
                    sub.pending_y = y;
                    sub.x = x;
                    sub.y = y;
                    state.mark_scene_dirty();
                }
            }
            wl_subsurface::Request::PlaceAbove { sibling } => {
                reorder_subsurface(state, *sub_id, surface_id(&sibling), true);
            }
            wl_subsurface::Request::PlaceBelow { sibling } => {
                reorder_subsurface(state, *sub_id, surface_id(&sibling), false);
            }
            wl_subsurface::Request::SetSync
            | wl_subsurface::Request::SetDesync
            | wl_subsurface::Request::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &WlSubsurface,
        sub_id: &SubsurfaceId,
    ) {
        if let Some(sub) = state.subsurfaces.remove(sub_id) {
            if let Some(p) = state.surfaces.get_mut(&sub.parent_id) {
                p.subsurfaces_below.retain(|id| id != sub_id);
                p.subsurfaces_above.retain(|id| id != sub_id);
            }
            if let Some(s) = state.surfaces.get_mut(&sub.surface_id)
                && s.role == SurfaceRole::Subsurface(*sub_id)
            {
                s.role = SurfaceRole::None;
            }
            state.mark_scene_dirty();
        }
    }
}

fn reorder_subsurface(
    state: &mut CompositorState,
    sub_id: SubsurfaceId,
    sibling: Option<SurfaceId>,
    above: bool,
) {
    let Some(parent_id) = state.subsurfaces.get(&sub_id).map(|s| s.parent_id) else {
        return;
    };
    let Some(parent) = state.surfaces.get_mut(&parent_id) else {
        return;
    };
    parent.subsurfaces_below.retain(|id| *id != sub_id);
    parent.subsurfaces_above.retain(|id| *id != sub_id);
    if sibling == Some(parent_id) {
        if above {
            parent.subsurfaces_above.insert(0, sub_id);
        } else {
            parent.subsurfaces_below.push(sub_id);
        }
    } else if above {
        parent.subsurfaces_above.push(sub_id);
    } else {
        parent.subsurfaces_below.insert(0, sub_id);
    }
    state.mark_scene_dirty();
}

impl GlobalDispatch<WpViewporter, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WpViewporter>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WpViewporter, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpViewporter,
        request: wp_viewporter::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wp_viewporter::Request::GetViewport { id, surface } = request {
            let Some(sid) = surface_id(&surface) else {
                data_init.init(id, ViewportId(0));
                return;
            };
            if let Some(s) = state.surfaces.get_mut(&sid) {
                if s.has_viewport {
                    resource.post_error(
                        wp_viewporter::Error::ViewportExists,
                        "surface already has wp_viewport",
                    );
                    data_init.init(id, ViewportId(0));
                    return;
                }
                s.has_viewport = true;
            }
            let vid = ViewportId(state.alloc_id());
            data_init.init(id, vid);
            state.viewports.insert(vid, sid);
        }
    }
}

impl Dispatch<WpViewport, ViewportId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WpViewport,
        request: wp_viewport::Request,
        vid: &ViewportId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let Some(&sid) = state.viewports.get(vid) else {
            return;
        };
        let Some(s) = state.surfaces.get_mut(&sid) else {
            return;
        };
        match request {
            wp_viewport::Request::SetSource {
                x,
                y,
                width,
                height,
            } => {
                s.pending.viewport_src =
                    if x == -1.0 && y == -1.0 && width == -1.0 && height == -1.0 {
                        Some(None)
                    } else {
                        Some(Some((x, y, width, height)))
                    };
            }
            wp_viewport::Request::SetDestination { width, height } => {
                s.pending.viewport_dst = if width == -1 && height == -1 {
                    Some(None)
                } else {
                    Some(Some((width, height)))
                };
            }
            wp_viewport::Request::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _client: ClientId, _resource: &WpViewport, vid: &ViewportId) {
        if let Some(sid) = state.viewports.remove(vid)
            && let Some(s) = state.surfaces.get_mut(&sid)
        {
            s.has_viewport = false;
            s.pending.viewport_src = Some(None);
            s.pending.viewport_dst = Some(None);
        }
    }
}

impl GlobalDispatch<WpFractionalScaleManagerV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WpFractionalScaleManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WpFractionalScaleManagerV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WpFractionalScaleManagerV1,
        request: wp_fractional_scale_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wp_fractional_scale_manager_v1::Request::GetFractionalScale { id, surface } = request
        {
            let fid = FractionalScaleId(state.alloc_id());
            let obj = data_init.init(id, fid);
            obj.preferred_scale(state.output.config.fractional_scale_120());
            if let Some(sid) = surface_id(&surface)
                && let Some(s) = state.surfaces.get_mut(&sid)
            {
                s.fractional_scale = Some(obj);
                state.fractional_scales.insert(fid, sid);
            }
        }
    }
}

impl Dispatch<WpFractionalScaleV1, FractionalScaleId> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WpFractionalScaleV1,
        _request: wp_fractional_scale_v1::Request,
        _data: &FractionalScaleId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &WpFractionalScaleV1,
        fid: &FractionalScaleId,
    ) {
        if let Some(sid) = state.fractional_scales.remove(fid)
            && let Some(s) = state.surfaces.get_mut(&sid)
        {
            s.fractional_scale = None;
        }
    }
}

impl GlobalDispatch<ZwpLinuxExplicitSynchronizationV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwpLinuxExplicitSynchronizationV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwpLinuxExplicitSynchronizationV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwpLinuxExplicitSynchronizationV1,
        request: zwp_linux_explicit_synchronization_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwp_linux_explicit_synchronization_v1::Request::GetSynchronization { id, surface } =
            request
        {
            let Some(sid) = surface_id(&surface) else {
                data_init.init(id, SyncSurfaceId(0));
                return;
            };
            if let Some(s) = state.surfaces.get_mut(&sid) {
                if s.has_sync {
                    resource.post_error(
                        zwp_linux_explicit_synchronization_v1::Error::SynchronizationExists,
                        "surface already has explicit synchronization object",
                    );
                    data_init.init(id, SyncSurfaceId(0));
                    return;
                }
                s.has_sync = true;
            }
            let sync_id = SyncSurfaceId(state.alloc_id());
            data_init.init(id, sync_id);
            state.sync_surfaces.insert(sync_id, sid);
        }
    }
}

impl Dispatch<ZwpLinuxSurfaceSynchronizationV1, SyncSurfaceId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwpLinuxSurfaceSynchronizationV1,
        request: zwp_linux_surface_synchronization_v1::Request,
        sync_id: &SyncSurfaceId,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let Some(&sid) = state.sync_surfaces.get(sync_id) else {
            return;
        };
        match request {
            zwp_linux_surface_synchronization_v1::Request::SetAcquireFence { fd } => {
                if let Some(s) = state.surfaces.get_mut(&sid) {
                    s.pending.acquire_fence = Some(fd);
                }
            }
            zwp_linux_surface_synchronization_v1::Request::GetRelease { release } => {
                let rel = data_init.init(release, ());
                if let Some(s) = state.surfaces.get_mut(&sid) {
                    s.pending.buffer_release = Some(rel);
                }
            }
            zwp_linux_surface_synchronization_v1::Request::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &ZwpLinuxSurfaceSynchronizationV1,
        sync_id: &SyncSurfaceId,
    ) {
        if let Some(sid) = state.sync_surfaces.remove(sync_id)
            && let Some(s) = state.surfaces.get_mut(&sid)
        {
            s.has_sync = false;
        }
    }
}

impl Dispatch<ZwpLinuxBufferReleaseV1, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZwpLinuxBufferReleaseV1,
        _request: zwp_linux_buffer_release_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}
