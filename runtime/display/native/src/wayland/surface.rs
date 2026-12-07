//! `wl_compositor` v6, `wl_surface`, `wl_region`, and `wl_callback`.

use std::collections::VecDeque;
use std::os::fd::OwnedFd;
use std::sync::Arc;

use wayland_protocols::wp::fractional_scale::v1::server::wp_fractional_scale_v1::WpFractionalScaleV1;
use wayland_protocols::wp::linux_drm_syncobj::v1::server::wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1;
use wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::WpPresentationFeedback;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    backend::ClientId,
    protocol::{
        wl_buffer::WlBuffer,
        wl_callback::{self, WlCallback},
        wl_compositor::{self, WlCompositor},
        wl_output::Transform,
        wl_region::{self, WlRegion},
        wl_surface::{self, WlSurface},
    },
};

use crate::bridge::{ADATASPACE_SRGB, HdrStaticMetadata};
use crate::pixel::PixelRect;
use crate::syncobj_registry::TimelineSyncobj;

use super::buffer::{BufferId, buffer_id};
use super::commit::enqueue_commit;
use super::shell::{LayerSurfaceId, PopupId, ToplevelId};
use super::state::CompositorState;
use super::syncobj::SyncPoint;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SurfaceId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RegionId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SubsurfaceId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ViewportId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FractionalScaleId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SyncSurfaceId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SyncTimelineId(pub u64);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceRole {
    None,
    Toplevel(ToplevelId),
    Popup(PopupId),
    Layer(LayerSurfaceId),
    Subsurface(SubsurfaceId),
    Cursor,
    DragIcon,
}

pub const MAX_2D_SLOTS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotSync {
    /// Slot has never been uploaded (or was just lazily allocated) and requires a full upload.
    Uninitialized,
    /// Slot contains the exact pixels of the latest commit.
    Current,
    /// Slot lags behind the latest commit by the union of damage rects since its last upload.
    Behind(PixelRect),
}

/// Staging `AHardwareBuffer` pool (2 eager slots + 1 lazy slot on contention) for a 2D `wl_shm`
/// surface. Uploading into a non-busy slot prevents tearing and `AHardwareBuffer_lock` contention
/// with SurfaceFlinger/HWC scanout and async in-flight Tier 1 transactions, while `slot_sync`
/// keeps partial-damage uploads lossless across slot switches.
#[derive(Clone, Copy, Debug)]
pub struct Persistent2dCb {
    pub slots: [u32; MAX_2D_SLOTS],
    pub slot_sync: [SlotSync; MAX_2D_SLOTS],
    pub front_idx: usize,
    pub width: i32,
    pub height: i32,
    pub drm_fourcc: u32,
}

#[derive(Debug)]
pub enum SurfaceContent {
    None,
    Texture {
        cb_handle: u32,
        buf_width: i32,
        buf_height: i32,
        drm_fourcc: u32,
        y_invert: bool,
        acquire_fence: Option<OwnedFd>,
    },
    SolidColor {
        r: u8,
        g: u8,
        b: u8,
        a: u8,
    },
}

pub struct PendingRelease {
    pub cb_handle: u32,
    pub buffer: WlBuffer,
    pub release_point: Option<SyncPoint>,
}

impl PendingRelease {
    pub fn send(self) {
        self.send_with_fence(None);
    }

    pub fn send_with_fence(self, fence: Option<OwnedFd>) {
        if let Some(rp) = self.release_point {
            rp.signal_with_fence(fence);
        }
        if self.buffer.is_alive() {
            self.buffer.release();
        }
    }
}

pub struct PendingSurfaceState {
    pub buffer: Option<Option<BufferId>>,
    pub buffer_scale: i32,
    pub buffer_transform: Transform,
    pub damage_surface: Vec<IRect>,
    pub damage_buffer: Vec<IRect>,
    pub opaque_region: Option<Vec<IRect>>,
    pub input_region: Option<Option<Vec<IRect>>>,
    pub frame_callbacks: Vec<WlCallback>,
    pub presentation_feedbacks: Vec<WpPresentationFeedback>,
    pub acquire_point: Option<SyncPoint>,
    pub release_point: Option<SyncPoint>,
    pub viewport_src: Option<Option<(f64, f64, f64, f64)>>,
    pub viewport_dst: Option<Option<(i32, i32)>>,
    pub dataspace: Option<i32>,
    pub hdr_metadata: Option<HdrStaticMetadata>,
    pub allow_tearing: Option<bool>,
    pub fifo_set_barrier: bool,
    pub fifo_wait_barrier: bool,
}

impl Default for PendingSurfaceState {
    fn default() -> Self {
        Self {
            buffer: None,
            buffer_scale: 1,
            buffer_transform: Transform::Normal,
            damage_surface: Vec::new(),
            damage_buffer: Vec::new(),
            opaque_region: None,
            input_region: None,
            frame_callbacks: Vec::new(),
            presentation_feedbacks: Vec::new(),
            acquire_point: None,
            release_point: None,
            viewport_src: None,
            viewport_dst: None,
            dataspace: None,
            hdr_metadata: None,
            allow_tearing: None,
            fifo_set_barrier: false,
            fifo_wait_barrier: false,
        }
    }
}

pub struct QueuedCommit {
    pub seq: u64,
    pub buffer: Option<Option<BufferId>>,
    pub buffer_scale: i32,
    pub buffer_transform: Transform,
    pub damage_surface: Vec<IRect>,
    pub damage_buffer: Vec<IRect>,
    pub opaque_region: Option<Vec<IRect>>,
    pub input_region: Option<Option<Vec<IRect>>>,
    pub frame_callbacks: Vec<WlCallback>,
    pub presentation_feedbacks: Vec<WpPresentationFeedback>,
    pub acquire_point: Option<SyncPoint>,
    pub release_point: Option<SyncPoint>,
    pub viewport_src: Option<Option<(f64, f64, f64, f64)>>,
    pub viewport_dst: Option<Option<(i32, i32)>>,
    pub dataspace: Option<i32>,
    pub hdr_metadata: Option<HdrStaticMetadata>,
    pub allow_tearing: Option<bool>,
    pub fifo_set_barrier: bool,
    pub wait_fifo_barrier: bool,
    pub pending_waiter: Option<(Arc<TimelineSyncobj>, u64)>,
    pub acquired_sync_fd: Option<OwnedFd>,
    pub fence_armed: bool,
    pub fence_ready: bool,
}

pub struct CurrentSurfaceState {
    pub content: SurfaceContent,
    pub buffer_scale: i32,
    pub buffer_transform: Transform,
    pub opaque_rects: Vec<IRect>,
    pub input_rects: Option<Vec<IRect>>,
    pub viewport_src: Option<(f64, f64, f64, f64)>,
    pub viewport_dst: Option<(i32, i32)>,
    pub dataspace: i32,
    pub hdr_metadata: HdrStaticMetadata,
    pub allow_tearing: bool,
    pub cb_2d: Option<Persistent2dCb>,
    pub held_3d_release: Option<PendingRelease>,
    pub pending_present_damage: Option<PixelRect>,
    pub needs_full_present_damage: bool,
}

impl Default for CurrentSurfaceState {
    fn default() -> Self {
        Self {
            content: SurfaceContent::None,
            buffer_scale: 1,
            buffer_transform: Transform::Normal,
            opaque_rects: Vec::new(),
            input_rects: None,
            viewport_src: None,
            viewport_dst: None,
            dataspace: ADATASPACE_SRGB,
            hdr_metadata: HdrStaticMetadata::default(),
            allow_tearing: false,
            cb_2d: None,
            held_3d_release: None,
            pending_present_damage: None,
            needs_full_present_damage: true,
        }
    }
}

pub struct SurfaceState {
    pub id: SurfaceId,
    pub client_id: ClientId,
    pub resource: WlSurface,
    pub role: SurfaceRole,
    pub pending: PendingSurfaceState,
    pub commit_queue: VecDeque<QueuedCommit>,
    pub cached_commits: VecDeque<QueuedCommit>,
    pub current: CurrentSurfaceState,
    pub subsurfaces_below: Vec<SubsurfaceId>,
    pub subsurfaces_above: Vec<SubsurfaceId>,
    pub fractional_scale: Option<WpFractionalScaleV1>,
    pub has_viewport: bool,
    pub has_fifo: bool,
    pub fifo_barrier_pending: bool,
    pub has_tearing_control: bool,
    pub has_color_surface: bool,
    pub sync_surface: Option<WpLinuxDrmSyncobjSurfaceV1>,
}

impl SurfaceState {
    pub fn logical_size(&self) -> Option<(i32, i32)> {
        if let Some((dw, dh)) = self.current.viewport_dst {
            return Some((dw.max(1), dh.max(1)));
        }
        if let Some((_, _, sw, sh)) = self.current.viewport_src {
            return Some((sw.round().max(1.0) as i32, sh.round().max(1.0) as i32));
        }
        match self.current.content {
            SurfaceContent::None => None,
            SurfaceContent::SolidColor { .. } => Some((1, 1)),
            SurfaceContent::Texture {
                buf_width,
                buf_height,
                ..
            } => {
                let scale = self.current.buffer_scale.max(1);
                let (w, h) = match self.current.buffer_transform {
                    Transform::_90
                    | Transform::_270
                    | Transform::Flipped90
                    | Transform::Flipped270 => (buf_height, buf_width),
                    _ => (buf_width, buf_height),
                };
                Some(((w / scale).max(1), (h / scale).max(1)))
            }
        }
    }

    pub fn is_mapped(&self) -> bool {
        !matches!(self.current.content, SurfaceContent::None)
    }

    pub fn opaque_covers_surface(&self) -> bool {
        let Some((w, h)) = self.logical_size() else {
            return false;
        };
        self.current.opaque_rects.iter().any(|r| {
            r.x <= 0
                && r.y <= 0
                && r.x.saturating_add(r.width) >= w
                && r.y.saturating_add(r.height) >= h
        })
    }

    pub fn contains_input_point(&self, local_x: f64, local_y: f64) -> bool {
        let Some((w, h)) = self.logical_size() else {
            return false;
        };
        if local_x < 0.0 || local_y < 0.0 || local_x >= f64::from(w) || local_y >= f64::from(h) {
            return false;
        }
        let Some(rects) = &self.current.input_rects else {
            return true;
        };
        rects.iter().any(|r| {
            local_x >= f64::from(r.x)
                && local_y >= f64::from(r.y)
                && local_x < f64::from(r.x.saturating_add(r.width))
                && local_y < f64::from(r.y.saturating_add(r.height))
        })
    }
}

pub struct SubsurfaceState {
    pub surface_id: SurfaceId,
    pub parent_id: SurfaceId,
    pub x: i32,
    pub y: i32,
    pub pending_x: i32,
    pub pending_y: i32,
    pub synchronized: bool,
    pub pending_placement: Option<(SurfaceId, bool)>,
}

#[derive(Default)]
pub struct RegionData {
    pub rects: Vec<IRect>,
}

pub fn surface_id(resource: &WlSurface) -> Option<SurfaceId> {
    resource.data::<SurfaceId>().copied()
}

pub fn cleanup_surface(state: &mut CompositorState, sid: SurfaceId) {
    let Some(mut surf) = state.surfaces.remove(&sid) else {
        return;
    };
    for commit in surf
        .commit_queue
        .drain(..)
        .chain(surf.cached_commits.drain(..))
    {
        if let Some((tl, waiter_id)) = commit.pending_waiter {
            tl.cancel_waiter(waiter_id);
        }
        if let Some(rp) = commit.release_point {
            rp.signal_immediate();
        }
    }
    if let Some(cb2d) = surf.current.cb_2d {
        for handle in cb2d.slots {
            if handle != 0 {
                state.defer_close_cb(handle);
            }
        }
    }
    if let Some(rel) = surf.current.held_3d_release {
        rel.send();
    }
    super::shell::on_surface_destroyed(state, sid);
    super::seat::on_surface_destroyed(state, sid);
    super::ime::on_surface_destroyed(state, sid);
    super::dnd::on_surface_destroyed(state, sid);
    super::gestures::on_surface_destroyed(state, sid);
    state.mark_scene_dirty();
}

// ---------------------------------------------------------------------------
// Dispatch implementations
// ---------------------------------------------------------------------------

impl GlobalDispatch<WlCompositor, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WlCompositor>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WlCompositor, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &WlCompositor,
        request: wl_compositor::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_compositor::Request::CreateSurface { id } => {
                let sid = SurfaceId(state.alloc_id());
                let resource = data_init.init(id, sid);
                if resource.version() >= 6 {
                    resource.preferred_buffer_scale(state.output.config.integer_scale());
                    resource.preferred_buffer_transform(Transform::Normal);
                }
                state.surfaces.insert(
                    sid,
                    SurfaceState {
                        id: sid,
                        client_id: client.id(),
                        resource,
                        role: SurfaceRole::None,
                        pending: PendingSurfaceState::default(),
                        commit_queue: VecDeque::new(),
                        cached_commits: VecDeque::new(),
                        current: CurrentSurfaceState::default(),
                        subsurfaces_below: Vec::new(),
                        subsurfaces_above: Vec::new(),
                        fractional_scale: None,
                        has_viewport: false,
                        has_fifo: false,
                        fifo_barrier_pending: false,
                        has_tearing_control: false,
                        has_color_surface: false,
                        sync_surface: None,
                    },
                );
            }
            wl_compositor::Request::CreateRegion { id } => {
                let rid = RegionId(state.alloc_id());
                data_init.init(id, rid);
                state.regions.insert(rid, RegionData::default());
            }
            _ => {}
        }
    }
}

impl Dispatch<WlSurface, SurfaceId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WlSurface,
        request: wl_surface::Request,
        sid: &SurfaceId,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_surface::Request::Attach { buffer, .. } => {
                let bid = buffer.and_then(|b| buffer_id(&b));
                if let Some(s) = state.surfaces.get_mut(sid) {
                    s.pending.buffer = Some(bid);
                }
            }
            wl_surface::Request::Damage {
                x,
                y,
                width,
                height,
            } => {
                if let Some(s) = state.surfaces.get_mut(sid) {
                    s.pending.damage_surface.push(IRect {
                        x,
                        y,
                        width,
                        height,
                    });
                }
            }
            wl_surface::Request::DamageBuffer {
                x,
                y,
                width,
                height,
            } => {
                if let Some(s) = state.surfaces.get_mut(sid) {
                    s.pending.damage_buffer.push(IRect {
                        x,
                        y,
                        width,
                        height,
                    });
                }
            }
            wl_surface::Request::Frame { callback } => {
                let cb = data_init.init(callback, ());
                if let Some(s) = state.surfaces.get_mut(sid) {
                    s.pending.frame_callbacks.push(cb);
                }
            }
            wl_surface::Request::SetOpaqueRegion { region } => {
                let rects = region
                    .and_then(|r| r.data::<RegionId>().copied())
                    .and_then(|rid| state.regions.get(&rid))
                    .map(|r| r.rects.clone())
                    .unwrap_or_default();
                if let Some(s) = state.surfaces.get_mut(sid) {
                    s.pending.opaque_region = Some(rects);
                }
            }
            wl_surface::Request::SetInputRegion { region } => {
                let rects = region
                    .and_then(|r| r.data::<RegionId>().copied())
                    .and_then(|rid| state.regions.get(&rid))
                    .map(|r| r.rects.clone());
                if let Some(s) = state.surfaces.get_mut(sid) {
                    s.pending.input_region = Some(rects);
                }
            }
            wl_surface::Request::SetBufferScale { scale } => {
                if let Some(s) = state.surfaces.get_mut(sid) {
                    s.pending.buffer_scale = scale.max(1);
                }
            }
            wl_surface::Request::SetBufferTransform { transform } => {
                if let Ok(t) = transform.into_result()
                    && let Some(s) = state.surfaces.get_mut(sid)
                {
                    s.pending.buffer_transform = t;
                }
            }
            wl_surface::Request::Commit => enqueue_commit(state, *sid),
            wl_surface::Request::Destroy | wl_surface::Request::Offset { .. } => {}
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _client: ClientId, _resource: &WlSurface, sid: &SurfaceId) {
        cleanup_surface(state, *sid);
    }
}

impl Dispatch<WlRegion, RegionId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WlRegion,
        request: wl_region::Request,
        rid: &RegionId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_region::Request::Add {
                x,
                y,
                width,
                height,
            } => {
                if let Some(reg) = state.regions.get_mut(rid) {
                    reg.rects.push(IRect {
                        x,
                        y,
                        width,
                        height,
                    });
                }
            }
            wl_region::Request::Subtract { .. } | wl_region::Request::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _client: ClientId, _resource: &WlRegion, rid: &RegionId) {
        state.regions.remove(rid);
    }
}

impl Dispatch<WlCallback, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WlCallback,
        _request: wl_callback::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}
