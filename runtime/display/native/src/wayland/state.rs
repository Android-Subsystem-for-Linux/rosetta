//! Central `CompositorState` uniting all Wayland protocol modules, scene submission,
//! async `FrameResult` handling, and refcount-safe `ColorBuffer` deferred closing.

use std::collections::{HashMap, HashSet};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::Arc;
use std::time::Instant;

use calloop::channel::Sender as CalloopSender;
use calloop::generic::Generic;
use calloop::{Interest, LoopHandle, Mode, PostAction};
use wayland_protocols::ext::data_control::v1::server::ext_data_control_manager_v1::ExtDataControlManagerV1;
use wayland_protocols::wp::color_management::v1::server::wp_color_manager_v1::WpColorManagerV1;
use wayland_protocols::wp::cursor_shape::v1::server::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
use wayland_protocols::wp::fifo::v1::server::wp_fifo_manager_v1::WpFifoManagerV1;
use wayland_protocols::wp::fractional_scale::v1::server::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use wayland_protocols::wp::idle_inhibit::zv1::server::zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1;
use wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1;
use wayland_protocols::wp::linux_drm_syncobj::v1::server::wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1;
use wayland_protocols::wp::pointer_constraints::zv1::server::zwp_pointer_constraints_v1::ZwpPointerConstraintsV1;
use wayland_protocols::wp::pointer_gestures::zv1::server::zwp_pointer_gestures_v1::ZwpPointerGesturesV1;
use wayland_protocols::wp::presentation_time::server::wp_presentation::WpPresentation;
use wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::WpPresentationFeedback;
use wayland_protocols::wp::relative_pointer::zv1::server::zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1;
use wayland_protocols::wp::single_pixel_buffer::v1::server::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1;
use wayland_protocols::wp::tearing_control::v1::server::wp_tearing_control_manager_v1::WpTearingControlManagerV1;
use wayland_protocols::wp::text_input::zv3::server::zwp_text_input_manager_v3::ZwpTextInputManagerV3;
use wayland_protocols::wp::viewporter::server::wp_viewporter::WpViewporter;
use wayland_protocols::xdg::activation::v1::server::xdg_activation_v1::XdgActivationV1;
use wayland_protocols::xdg::decoration::zv1::server::zxdg_decoration_manager_v1::ZxdgDecorationManagerV1;
use wayland_protocols::xdg::shell::server::xdg_wm_base::XdgWmBase;
use wayland_protocols::xdg::xdg_output::zv1::server::zxdg_output_manager_v1::ZxdgOutputManagerV1;
use wayland_protocols_wlr::data_control::v1::server::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1;
use wayland_protocols_wlr::layer_shell::v1::server::zwlr_layer_shell_v1::ZwlrLayerShellV1;
use wayland_server::backend::ClientId;
use wayland_server::protocol::{
    wl_callback::WlCallback, wl_compositor::WlCompositor,
    wl_data_device_manager::WlDataDeviceManager, wl_output::WlOutput, wl_seat::WlSeat,
    wl_shm::WlShm, wl_subcompositor::WlSubcompositor,
};
use wayland_server::{DisplayHandle, Resource};

use crate::bridge::{DisplayBackend, FrameResult};
use crate::gpu_registry::GpuRegistry;
use crate::pixel::DmabufFormatSet;
use crate::syncobj_registry::{SyncobjRegistry, TimelineSyncobj, poll_fd_ready};

use super::WaylandEvents;
use super::activation::ActivationState;
use super::buffer::BufferStore;
use super::clipboard::ClipboardState;
use super::color_management::ColorManagementState;
use super::gestures::GesturesAndIdleState;
use super::ime::ImeState;
use super::output::{DisplayConfig, OutputState};
use super::presentation_ext::PresentationExtState;
use super::scene;
use super::seat::SeatState;
use super::shell::{self, ShellState};
use super::surface::{
    FractionalScaleId, PendingRelease, RegionData, RegionId, SubsurfaceId, SubsurfaceState,
    SurfaceId, SurfaceState, SyncSurfaceId, SyncTimelineId, ViewportId, cleanup_surface,
};

pub struct SyncWakeMsg {
    pub sid: SurfaceId,
    pub seq: u64,
    pub fence_fd: Option<OwnedFd>,
}

struct InFlightFrame {
    seq: u64,
    submitted: bool,
    referenced_cbs: HashSet<u32>,
    frame_callbacks: Vec<WlCallback>,
    presentation_feedbacks: Vec<WpPresentationFeedback>,
}

struct DeferredRelease {
    retired_before_seq: u64,
    release: PendingRelease,
}

pub struct CompositorState {
    pub dh: DisplayHandle,
    pub loop_handle: LoopHandle<'static, CompositorState>,
    pub backend: Arc<dyn DisplayBackend>,
    pub gpu_registry: Arc<GpuRegistry>,
    pub syncobj_registry: Arc<SyncobjRegistry>,
    pub sync_wake_tx: CalloopSender<SyncWakeMsg>,
    pub events: Arc<dyn WaylandEvents>,
    pub output: OutputState,
    pub dmabuf_formats: DmabufFormatSet,
    pub buffers: BufferStore,
    pub surfaces: HashMap<SurfaceId, SurfaceState>,
    pub regions: HashMap<RegionId, RegionData>,
    pub subsurfaces: HashMap<SubsurfaceId, SubsurfaceState>,
    pub viewports: HashMap<ViewportId, SurfaceId>,
    pub fractional_scales: HashMap<FractionalScaleId, SurfaceId>,
    pub sync_surfaces: HashMap<SyncSurfaceId, SurfaceId>,
    pub sync_timelines: HashMap<SyncTimelineId, Arc<TimelineSyncobj>>,
    pub presentation_ext: PresentationExtState,
    pub activation: ActivationState,
    pub color_mgmt: ColorManagementState,
    pub gestures: GesturesAndIdleState,
    pub shell: ShellState,
    pub seat: SeatState,
    pub ime: ImeState,
    pub clipboard: ClipboardState,
    pub default_cursor_cb: Option<u32>,
    pub pending_frame_callbacks: Vec<WlCallback>,
    pub pending_presentation_feedbacks: Vec<WpPresentationFeedback>,
    deferred_releases: Vec<DeferredRelease>,
    in_flight: Vec<InFlightFrame>,
    displayed_cbs: HashSet<u32>,
    deferred_close_cbs: Vec<u32>,
    scene_dirty: bool,
    visible: bool,
    start_instant: Instant,
    next_id: u64,
    next_serial: u32,
    next_frame_seq: u64,
}

impl CompositorState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        dh: DisplayHandle,
        loop_handle: LoopHandle<'static, CompositorState>,
        backend: Arc<dyn DisplayBackend>,
        gpu_registry: Arc<GpuRegistry>,
        syncobj_registry: Arc<SyncobjRegistry>,
        sync_wake_tx: CalloopSender<SyncWakeMsg>,
        events: Arc<dyn WaylandEvents>,
        initial_config: DisplayConfig,
        dmabuf_formats: DmabufFormatSet,
    ) -> Result<Self, String> {
        let seat = SeatState::new()?;
        let state = Self {
            dh,
            loop_handle,
            backend,
            gpu_registry,
            syncobj_registry,
            sync_wake_tx,
            events,
            output: OutputState::new(initial_config),
            dmabuf_formats,
            buffers: BufferStore::default(),
            surfaces: HashMap::new(),
            regions: HashMap::new(),
            subsurfaces: HashMap::new(),
            viewports: HashMap::new(),
            fractional_scales: HashMap::new(),
            sync_surfaces: HashMap::new(),
            sync_timelines: HashMap::new(),
            presentation_ext: PresentationExtState::default(),
            activation: ActivationState::default(),
            color_mgmt: ColorManagementState::default(),
            gestures: GesturesAndIdleState::default(),
            shell: ShellState::default(),
            seat,
            ime: ImeState::default(),
            clipboard: ClipboardState::default(),
            default_cursor_cb: None,
            pending_frame_callbacks: Vec::new(),
            pending_presentation_feedbacks: Vec::new(),
            deferred_releases: Vec::new(),
            in_flight: Vec::new(),
            displayed_cbs: HashSet::new(),
            deferred_close_cbs: Vec::new(),
            scene_dirty: false,
            visible: false,
            start_instant: Instant::now(),
            next_id: 1,
            next_serial: 1,
            next_frame_seq: 1,
        };
        state.register_globals();
        Ok(state)
    }

    fn register_globals(&self) {
        let dh = &self.dh;
        dh.create_global::<Self, WlCompositor, _>(6, ());
        dh.create_global::<Self, WlSubcompositor, _>(1, ());
        dh.create_global::<Self, WlShm, _>(1, ());
        dh.create_global::<Self, WlOutput, _>(4, ());
        dh.create_global::<Self, ZxdgOutputManagerV1, _>(3, ());
        dh.create_global::<Self, WpViewporter, _>(1, ());
        dh.create_global::<Self, WpFractionalScaleManagerV1, _>(1, ());
        dh.create_global::<Self, WpPresentation, _>(1, ());
        dh.create_global::<Self, WpSinglePixelBufferManagerV1, _>(1, ());
        dh.create_global::<Self, ZwpLinuxDmabufV1, _>(4, ());
        dh.create_global::<Self, WpLinuxDrmSyncobjManagerV1, _>(1, ());
        dh.create_global::<Self, WpFifoManagerV1, _>(1, ());
        dh.create_global::<Self, WpTearingControlManagerV1, _>(1, ());
        dh.create_global::<Self, WpColorManagerV1, _>(1, ());
        dh.create_global::<Self, XdgWmBase, _>(6, ());
        dh.create_global::<Self, XdgActivationV1, _>(1, ());
        dh.create_global::<Self, ZwlrLayerShellV1, _>(4, ());
        dh.create_global::<Self, ZxdgDecorationManagerV1, _>(1, ());
        dh.create_global::<Self, WlSeat, _>(9, ());
        dh.create_global::<Self, WpCursorShapeManagerV1, _>(1, ());
        dh.create_global::<Self, ZwpRelativePointerManagerV1, _>(1, ());
        dh.create_global::<Self, ZwpPointerConstraintsV1, _>(1, ());
        dh.create_global::<Self, ZwpPointerGesturesV1, _>(3, ());
        dh.create_global::<Self, ZwpIdleInhibitManagerV1, _>(1, ());
        dh.create_global::<Self, ZwpTextInputManagerV3, _>(1, ());
        dh.create_global::<Self, WlDataDeviceManager, _>(3, ());
        dh.create_global::<Self, ZwlrDataControlManagerV1, _>(2, ());
        dh.create_global::<Self, ExtDataControlManagerV1, _>(1, ());
    }

    pub fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub fn next_serial(&mut self) -> u32 {
        let s = self.next_serial;
        self.next_serial = self.next_serial.wrapping_add(1).max(1);
        s
    }

    pub fn mark_scene_dirty(&mut self) {
        self.scene_dirty = true;
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
        if visible {
            self.scene_dirty = true;
            self.maybe_submit_scene();
        } else {
            // Detached ANativeWindow no longer scans out `displayed_cbs`: drop those pins and
            // release any superseded 3D buffers not still referenced by an in-flight presentation.
            self.displayed_cbs.clear();
            self.drain_deferred_releases(None);
            self.drain_deferred_close_cbs();
            super::presentation_ext::clear_fifo_barriers_and_drain(self);
        }
    }

    pub fn is_cb_displayed(&self, cb_handle: u32) -> bool {
        cb_handle != 0 && self.displayed_cbs.contains(&cb_handle)
    }

    pub fn is_cb_presented_or_submitted(&self, cb_handle: u32) -> bool {
        cb_handle != 0
            && (self.displayed_cbs.contains(&cb_handle)
                || self
                    .in_flight
                    .iter()
                    .any(|f| f.submitted && f.referenced_cbs.contains(&cb_handle)))
    }

    pub fn is_cb_busy_on_display(&self, cb_handle: u32) -> bool {
        cb_handle != 0
            && (self.displayed_cbs.contains(&cb_handle)
                || self
                    .in_flight
                    .iter()
                    .any(|f| f.referenced_cbs.contains(&cb_handle)))
    }

    pub fn release_or_defer_3d_buffer(&mut self, release: PendingRelease) {
        if self.is_cb_busy_on_display(release.cb_handle) {
            self.deferred_releases.push(DeferredRelease {
                retired_before_seq: self.next_frame_seq,
                release,
            });
        } else {
            release.send();
        }
    }

    fn drain_deferred_releases(
        &mut self,
        mut presented: Option<(u64, &mut HashMap<u32, OwnedFd>)>,
    ) {
        if self.deferred_releases.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.deferred_releases);
        let mut keep = Vec::with_capacity(pending.len());
        for entry in pending {
            let cb = entry.release.cb_handle;
            let busy = self.is_cb_busy_on_display(cb);
            let superseded_same_cb = presented.as_ref().is_some_and(|&(presented_seq, _)| {
                presented_seq >= entry.retired_before_seq
                    && !self
                        .in_flight
                        .iter()
                        .any(|f| f.referenced_cbs.contains(&cb))
            });
            if !busy || superseded_same_cb {
                let fence = presented
                    .as_mut()
                    .and_then(|(_, fences)| fences.remove(&cb));
                self.dispatch_release(entry.release, fence);
            } else {
                keep.push(entry);
            }
        }
        self.deferred_releases = keep;
    }

    pub fn update_configure(&mut self, cfg: DisplayConfig) {
        let next = cfg.sanitized();
        if self.output.config == next {
            return;
        }
        self.output.broadcast_config(next);
        let frac = next.fractional_scale_120();
        let int_scale = next.integer_scale();
        for surf in self.surfaces.values() {
            if surf.resource.is_alive() && surf.resource.version() >= 6 {
                surf.resource.preferred_buffer_scale(int_scale);
            }
            if let Some(fs) = &surf.fractional_scale
                && fs.is_alive()
            {
                fs.preferred_scale(frac);
            }
        }
        shell::reconfigure_all_surfaces(self);
        self.scene_dirty = true;
        self.maybe_submit_scene();
    }

    pub fn update_scale(&mut self, scale: f32) {
        let mut cfg = self.output.config;
        cfg.scale = scale;
        self.update_configure(cfg);
    }

    pub fn update_display_metrics(
        &mut self,
        refresh_mhz: u32,
        phys_width_mm: u32,
        phys_height_mm: u32,
    ) {
        let mut cfg = self.output.config;
        if refresh_mhz >= 1_000 {
            cfg.refresh_mhz = refresh_mhz;
        }
        if phys_width_mm > 0 {
            cfg.phys_width_mm = phys_width_mm;
        }
        if phys_height_mm > 0 {
            cfg.phys_height_mm = phys_height_mm;
        }
        self.update_configure(cfg);
    }

    pub fn maybe_submit_scene(&mut self) {
        // At most 2 uncompleted ASurfaceTransactions in SurfaceFlinger keeps 120 Hz scanout
        // fed across SurfaceFlinger's ~2-VSYNC OnComplete pipeline without pinning 3-4 extra
        // buffers or inflating input-to-photon latency; newer commits coalesce directly on the
        // surface and release superseded 3D buffers immediately.
        let submitted_count = self.in_flight.iter().filter(|f| f.submitted).count();
        if !self.scene_dirty || !self.visible || submitted_count >= 2 || self.in_flight.len() >= 8 {
            return;
        }
        self.scene_dirty = false;
        let built = scene::build_scene(self);
        let seq = self.next_frame_seq;
        self.next_frame_seq += 1;

        let frame = InFlightFrame {
            seq,
            submitted: false,
            referenced_cbs: built.referenced_cbs,
            frame_callbacks: std::mem::take(&mut self.pending_frame_callbacks),
            presentation_feedbacks: std::mem::take(&mut self.pending_presentation_feedbacks),
        };
        self.in_flight.push(frame);
        self.backend.submit_scene(seq, built.layers);
    }

    pub fn handle_frame_result(&mut self, result: FrameResult) {
        if let FrameResult::Submitted { seq } = result {
            if let Some(frame) = self.in_flight.iter_mut().find(|f| f.seq == seq) {
                frame.submitted = true;
                let ms = self.start_instant.elapsed().as_millis() as u32;
                for cb in frame.frame_callbacks.drain(..) {
                    if cb.is_alive() {
                        cb.done(ms);
                    }
                }
            }
            super::presentation_ext::clear_fifo_barriers_and_drain(self);
            if self.scene_dirty {
                self.maybe_submit_scene();
            }
            return;
        }
        let seq = match result {
            FrameResult::Presented { seq, .. } | FrameResult::Discarded { seq } => seq,
            FrameResult::Submitted { .. } => unreachable!(),
        };
        let Some(pos) = self.in_flight.iter().position(|f| f.seq == seq) else {
            return;
        };
        let frame = self.in_flight.remove(pos);

        match result {
            FrameResult::Presented {
                vsync_time_ns,
                mut release_fences,
                ..
            } => {
                self.displayed_cbs = frame.referenced_cbs;
                self.drain_deferred_releases(Some((seq, &mut release_fences)));
                let ms = self.start_instant.elapsed().as_millis() as u32;
                for cb in frame.frame_callbacks {
                    if cb.is_alive() {
                        cb.done(ms);
                    }
                }
                self.output.send_presentation_presented(
                    frame.presentation_feedbacks,
                    vsync_time_ns,
                    seq,
                );
            }
            FrameResult::Discarded { .. } => {
                // Removing `frame` from `in_flight` above may free any superseded 3D buffers that
                // were only referenced by this never-presented scene, while keeping buffers still
                // displayed or in other in-flight transactions pinned.
                self.drain_deferred_releases(None);
                OutputState::send_presentation_discarded(frame.presentation_feedbacks);
                // Re-queue frame callbacks so clients resume once a frame actually presents.
                if !frame.frame_callbacks.is_empty() {
                    let mut combined = frame.frame_callbacks;
                    combined.append(&mut self.pending_frame_callbacks);
                    self.pending_frame_callbacks = combined;
                }
            }
            FrameResult::Submitted { .. } => unreachable!(),
        }

        self.drain_deferred_close_cbs();
        super::presentation_ext::clear_fifo_barriers_and_drain(self);
        if self.scene_dirty {
            self.maybe_submit_scene();
        }
    }

    fn dispatch_release(&self, rel: PendingRelease, fence: Option<OwnedFd>) {
        let Some(fd) = fence.filter(|f| !poll_fd_ready(f.as_fd())) else {
            rel.send_with_fence(None);
            return;
        };
        if let Some(rp) = rel.release_point {
            let watch_fd = fd.try_clone().ok();
            rp.signal_with_fence(Some(fd));
            if let Some(wfd) = watch_fd {
                let watch_rp = rp.clone();
                let source = Generic::new(wfd, Interest::READ, Mode::OneShot);
                if self
                    .loop_handle
                    .insert_source(source, move |_readiness, _fd, _state| {
                        watch_rp.timeline.mark_point_signaled(watch_rp.point);
                        Ok(PostAction::Remove)
                    })
                    .is_err()
                {
                    rp.timeline.mark_point_signaled(rp.point);
                }
            } else {
                rp.timeline.mark_point_signaled(rp.point);
            }
            if rel.buffer.is_alive() {
                rel.buffer.release();
            }
            return;
        }
        let wl_buf = rel.buffer;
        let cb_buf = wl_buf.clone();
        let source = Generic::new(fd, Interest::READ, Mode::OneShot);
        if self
            .loop_handle
            .insert_source(source, move |_readiness, _fd, _state| {
                if cb_buf.is_alive() {
                    cb_buf.release();
                }
                Ok(PostAction::Remove)
            })
            .is_err()
            && wl_buf.is_alive()
        {
            wl_buf.release();
        }
    }

    pub fn defer_close_cb(&mut self, cb_handle: u32) {
        if cb_handle != 0 {
            self.deferred_close_cbs.push(cb_handle);
            self.drain_deferred_close_cbs();
        }
    }

    fn drain_deferred_close_cbs(&mut self) {
        if self.deferred_close_cbs.is_empty() {
            return;
        }
        let mut keep = Vec::new();
        let pending = std::mem::take(&mut self.deferred_close_cbs);
        for cb in pending {
            if self.is_cb_still_referenced(cb) {
                keep.push(cb);
            } else {
                self.backend.close_color_buffer(cb);
            }
        }
        self.deferred_close_cbs = keep;
    }

    fn is_cb_still_referenced(&self, cb: u32) -> bool {
        if self.displayed_cbs.contains(&cb) || self.default_cursor_cb == Some(cb) {
            return true;
        }
        if self
            .in_flight
            .iter()
            .any(|f| f.referenced_cbs.contains(&cb))
        {
            return true;
        }
        if self.buffers.has_buffer_referencing_cb(cb) {
            return true;
        }
        self.surfaces
            .values()
            .any(|s| s.current.cb_2d.is_some_and(|c| c.slots.contains(&cb)))
    }

    pub fn handle_client_disconnected(&mut self, client_id: ClientId) {
        let sids: Vec<SurfaceId> = self
            .surfaces
            .values()
            .filter(|s| s.client_id == client_id)
            .map(|s| s.id)
            .collect();
        for sid in sids {
            cleanup_surface(self, sid);
        }
        self.output.cleanup_client(&client_id);
        super::seat::cleanup_client(self, &client_id);
        super::ime::cleanup_client(self, &client_id);
        super::clipboard::cleanup_client(self, &client_id);
        super::gestures::cleanup_client(self, &client_id);
        shell::notify_active_windows(self);
        self.drain_deferred_close_cbs();
        self.mark_scene_dirty();
    }

    pub fn shutdown_cleanup(&mut self) {
        self.displayed_cbs.clear();
        self.in_flight.clear();
        for entry in self.deferred_releases.drain(..) {
            entry.release.send();
        }
        if let Some(cb) = self.default_cursor_cb.take() {
            self.backend.close_color_buffer(cb);
        }
        let sids: Vec<SurfaceId> = self.surfaces.keys().copied().collect();
        for sid in sids {
            cleanup_surface(self, sid);
        }
        for (_, buf) in self.buffers.buffers.drain() {
            if let super::buffer::BufferKind::Dmabuf { cb_handle, .. } = buf.kind {
                self.deferred_close_cbs.push(cb_handle);
            }
        }
        for cb in self.deferred_close_cbs.drain(..) {
            self.backend.close_color_buffer(cb);
        }
    }
}
