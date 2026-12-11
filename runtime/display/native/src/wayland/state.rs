//! Central `CompositorState` uniting Smithay `wayland_frontend` globals, our 6 Android-specific
//! `Dispatch2` protocols, scene submission, async `FrameResult` handling, and refcount-safe
//! `ColorBuffer` deferred closing.

use std::collections::{HashMap, HashSet};
use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::time::Instant;

use calloop::LoopHandle;
use calloop::channel::Sender as CalloopSender;
use smithay::utils::Transform;
use smithay::wayland::compositor::{
    CompositorState as SmithayCompositorState, send_surface_state, with_states,
};
use smithay::wayland::fifo::FifoManagerState;
use smithay::wayland::fractional_scale::{FractionalScaleManagerState, with_fractional_scale};
use smithay::wayland::presentation::PresentationFeedbackCallback;
use smithay::wayland::single_pixel_buffer::SinglePixelBufferState;
use smithay::wayland::viewporter::ViewporterState;
use wayland_protocols::wp::color_management::v1::server::wp_color_manager_v1::WpColorManagerV1;
use wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1;
use wayland_protocols::wp::linux_drm_syncobj::v1::server::wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1;
use wayland_protocols::wp::tearing_control::v1::server::wp_tearing_control_manager_v1::WpTearingControlManagerV1;
use wayland_protocols_wlr::foreign_toplevel::v1::server::zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1;
use wayland_server::backend::{ClientId, ObjectId};
use wayland_server::protocol::{wl_callback::WlCallback, wl_shm::WlShm, wl_surface::WlSurface};
use wayland_server::{DisplayHandle, Resource};

use crate::bridge::{DisplayBackend, FrameResult};
use crate::gpu_registry::GpuRegistry;
use crate::pixel::DmabufFormatSet;
use crate::syncobj_registry::SyncobjRegistry;

use super::WaylandEvents;
use super::clipboard::ClipboardBridgeState;
use super::color_management::ColorManagerGlobalData;
use super::dmabuf::DmabufGlobalData;
use super::foreign_toplevel::{ForeignToplevelState, WlrForeignToplevelGlobalData};
use super::output::{DisplayConfig, OutputState};
use super::scene;
use super::seat::SeatBridgeState;
use super::shell::{self, ShellState};
use super::shm::ShmGlobalData;
use super::ssd::SsdState;
use super::ssd_render::TitlebarFontConfig;
use super::surface_state::{PendingRelease, cleanup_surface_render_state, surface_has_2d_cb};
use super::syncobj::SyncWakeMsg;
use super::syncobj_dispatch::SyncobjManagerData;
use super::tearing::{TearingManagerData, TrackedFifoBarrier};

struct InFlightFrame {
    seq: u64,
    submitted: bool,
    referenced_cbs: HashSet<u32>,
    frame_callbacks: Vec<WlCallback>,
    presentation_feedbacks: Vec<PresentationFeedbackCallback>,
    fifo_barriers: Vec<TrackedFifoBarrier>,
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
    pub dmabuf_formats: DmabufFormatSet,
    pub compositor_state: SmithayCompositorState,
    _viewporter: ViewporterState,
    _fractional_scale: FractionalScaleManagerState,
    _single_pixel_buffer: SinglePixelBufferState,
    _fifo: FifoManagerState,
    pub output: OutputState,
    pub shell: ShellState,
    pub foreign_toplevel: ForeignToplevelState,
    pub ssd: SsdState,
    pub seat: SeatBridgeState,
    pub clipboard: ClipboardBridgeState,
    pub live_surfaces: Vec<WlSurface>,
    pub default_cursor_cb: Option<u32>,
    pub pending_frame_callbacks: Vec<WlCallback>,
    pending_presentation_feedbacks: Vec<(ObjectId, PresentationFeedbackCallback)>,
    pending_fifo_barriers: Vec<TrackedFifoBarrier>,
    active_dmabuf_cbs: HashMap<u32, usize>,
    deferred_releases: Vec<DeferredRelease>,
    in_flight: Vec<InFlightFrame>,
    displayed_cbs: HashSet<u32>,
    deferred_close_cbs: Vec<u32>,
    scene_dirty: bool,
    visible: bool,
    start_instant: Instant,
    next_id: u64,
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
        titlebar_fonts: TitlebarFontConfig,
    ) -> Result<Self, String> {
        let compositor_state = SmithayCompositorState::new_v6::<Self>(&dh);
        let viewporter = ViewporterState::new::<Self>(&dh);
        let fractional_scale = FractionalScaleManagerState::new::<Self>(&dh);
        let single_pixel_buffer = SinglePixelBufferState::new::<Self>(&dh);
        let fifo = FifoManagerState::new::<Self>(&dh);
        let output = OutputState::new(&dh, initial_config);
        let shell = ShellState::new(&dh);
        let seat = SeatBridgeState::new(&dh)?;
        let clipboard = ClipboardBridgeState::new(&dh);

        let state = Self {
            dh,
            loop_handle,
            backend,
            gpu_registry,
            syncobj_registry,
            sync_wake_tx,
            events,
            dmabuf_formats,
            compositor_state,
            _viewporter: viewporter,
            _fractional_scale: fractional_scale,
            _single_pixel_buffer: single_pixel_buffer,
            _fifo: fifo,
            output,
            shell,
            foreign_toplevel: ForeignToplevelState::default(),
            ssd: SsdState::with_fonts(titlebar_fonts),
            seat,
            clipboard,
            live_surfaces: Vec::new(),
            default_cursor_cb: None,
            pending_frame_callbacks: Vec::new(),
            pending_presentation_feedbacks: Vec::new(),
            pending_fifo_barriers: Vec::new(),
            active_dmabuf_cbs: HashMap::new(),
            deferred_releases: Vec::new(),
            in_flight: Vec::new(),
            displayed_cbs: HashSet::new(),
            deferred_close_cbs: Vec::new(),
            scene_dirty: false,
            visible: false,
            start_instant: Instant::now(),
            next_id: 1,
            next_frame_seq: 1,
        };
        state.register_custom_globals();
        Ok(state)
    }

    fn register_custom_globals(&self) {
        let dh = &self.dh;
        dh.create_global::<Self, WlShm, _>(1, ShmGlobalData);
        dh.create_global::<Self, ZwpLinuxDmabufV1, _>(4, DmabufGlobalData);
        dh.create_global::<Self, WpLinuxDrmSyncobjManagerV1, _>(1, SyncobjManagerData);
        dh.create_global::<Self, WpTearingControlManagerV1, _>(1, TearingManagerData);
        dh.create_global::<Self, WpColorManagerV1, _>(1, ColorManagerGlobalData);
        dh.create_global::<Self, ZwlrForeignToplevelManagerV1, _>(3, WlrForeignToplevelGlobalData);
    }

    pub fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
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
            let discarded: Vec<PresentationFeedbackCallback> = self
                .pending_presentation_feedbacks
                .drain(..)
                .map(|(_, cb)| cb)
                .collect();
            super::output::OutputState::send_presentation_discarded(discarded);
            self.drain_deferred_releases(None);
            self.drain_deferred_close_cbs();
            super::tearing::clear_all_fifo_barriers_and_drain(self);
        }
    }

    pub fn discard_surface_presentation_feedbacks(&mut self, surface_id: &ObjectId) {
        if self.pending_presentation_feedbacks.is_empty() {
            return;
        }
        let mut keep = Vec::with_capacity(self.pending_presentation_feedbacks.len());
        let mut discarded = Vec::new();
        for (sid, cb) in std::mem::take(&mut self.pending_presentation_feedbacks) {
            if &sid == surface_id {
                discarded.push(cb);
            } else {
                keep.push((sid, cb));
            }
        }
        self.pending_presentation_feedbacks = keep;
        super::output::OutputState::send_presentation_discarded(discarded);
    }

    pub fn queue_presentation_feedbacks(
        &mut self,
        surface_id: &ObjectId,
        feedbacks: Vec<PresentationFeedbackCallback>,
    ) {
        if feedbacks.is_empty() {
            return;
        }
        if !self.visible {
            super::output::OutputState::send_presentation_discarded(feedbacks);
            return;
        }
        for cb in feedbacks {
            self.pending_presentation_feedbacks
                .push((surface_id.clone(), cb));
        }
    }

    pub fn take_all_tracked_fifo_barriers(&mut self) -> Vec<TrackedFifoBarrier> {
        let mut all = std::mem::take(&mut self.pending_fifo_barriers);
        for frame in &mut self.in_flight {
            all.append(&mut frame.fifo_barriers);
        }
        all
    }

    pub fn track_dmabuf_cb_added(&mut self, cb: u32) {
        if cb != 0 {
            *self.active_dmabuf_cbs.entry(cb).or_insert(0) += 1;
        }
    }

    pub fn track_dmabuf_cb_removed(&mut self, cb: u32) -> usize {
        if let Some(count) = self.active_dmabuf_cbs.get_mut(&cb) {
            *count = count.saturating_sub(1);
            let remaining = *count;
            if remaining == 0 {
                self.active_dmabuf_cbs.remove(&cb);
            }
            remaining
        } else {
            0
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
            let has_hardware_release_fence =
                presented
                    .as_ref()
                    .is_some_and(|&(presented_seq, ref fences)| {
                        presented_seq >= entry.retired_before_seq
                            && fences.contains_key(&cb)
                            && !self
                                .in_flight
                                .iter()
                                .any(|f| f.referenced_cbs.contains(&cb))
                    });
            if !busy || has_hardware_release_fence {
                let fence = presented
                    .as_mut()
                    .and_then(|(_, fences)| fences.remove(&cb));
                super::syncobj::dispatch_buffer_release(&self.loop_handle, entry.release, fence);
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
        let frac = f64::from(next.scale);
        let int_scale = next.integer_scale();
        self.live_surfaces
            .retain(wayland_server::Resource::is_alive);
        for surface in &self.live_surfaces {
            with_states(surface, |states| {
                send_surface_state(surface, states, int_scale, Transform::Normal);
                with_fractional_scale(states, |fs| fs.set_preferred_scale(frac));
            });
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

        let mut fifo_barriers = std::mem::take(&mut self.pending_fifo_barriers);
        fifo_barriers.extend(super::tearing::take_surface_fifo_barriers(self));

        let presentation_feedbacks: Vec<PresentationFeedbackCallback> = self
            .pending_presentation_feedbacks
            .drain(..)
            .map(|(_, cb)| cb)
            .collect();
        let frame = InFlightFrame {
            seq,
            submitted: false,
            referenced_cbs: built.referenced_cbs,
            frame_callbacks: std::mem::take(&mut self.pending_frame_callbacks),
            presentation_feedbacks,
            fifo_barriers,
        };
        self.in_flight.push(frame);
        self.backend.submit_scene(seq, built.layers);
    }

    pub fn handle_frame_result(&mut self, result: FrameResult) {
        if let FrameResult::Submitted { seq } = result {
            let barriers = if let Some(frame) = self.in_flight.iter_mut().find(|f| f.seq == seq) {
                frame.submitted = true;
                let ms = self.start_instant.elapsed().as_millis() as u32;
                for cb in frame.frame_callbacks.drain(..) {
                    if cb.is_alive() {
                        cb.done(ms);
                    }
                }
                std::mem::take(&mut frame.fifo_barriers)
            } else {
                Vec::new()
            };
            super::tearing::signal_fifo_barriers_and_drain(self, barriers);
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

        let mut barriers_to_signal = Vec::new();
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
                barriers_to_signal = frame.fifo_barriers;
            }
            FrameResult::Discarded { .. } => {
                self.drain_deferred_releases(None);
                OutputState::send_presentation_discarded(frame.presentation_feedbacks);
                if !frame.frame_callbacks.is_empty() {
                    let mut combined = frame.frame_callbacks;
                    combined.append(&mut self.pending_frame_callbacks);
                    self.pending_frame_callbacks = combined;
                }
                if !frame.fifo_barriers.is_empty() {
                    let mut combined = frame.fifo_barriers;
                    combined.append(&mut self.pending_fifo_barriers);
                    self.pending_fifo_barriers = combined;
                }
            }
            FrameResult::Submitted { .. } => unreachable!(),
        }

        self.drain_deferred_close_cbs();
        super::tearing::signal_fifo_barriers_and_drain(self, barriers_to_signal);
        if self.scene_dirty {
            self.maybe_submit_scene();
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
        if self.ssd.is_cb_referenced(cb) {
            return true;
        }
        self.live_surfaces
            .iter()
            .any(|s| s.is_alive() && surface_has_2d_cb(s, cb))
    }

    pub fn handle_client_disconnected(&mut self, client_id: &ClientId) {
        self.live_surfaces
            .retain(wayland_server::Resource::is_alive);
        super::foreign_toplevel::cleanup_client(self, client_id);
        super::clipboard::on_client_disconnected(self, client_id);
        super::seat_ext::refresh_idle_inhibit(self);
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
        for cb in self.ssd.take_all_cbs() {
            self.backend.close_color_buffer(cb);
        }
        let surfaces = std::mem::take(&mut self.live_surfaces);
        for surface in surfaces {
            cleanup_surface_render_state(self, &surface);
        }
        let discarded: Vec<PresentationFeedbackCallback> = self
            .pending_presentation_feedbacks
            .drain(..)
            .map(|(_, cb)| cb)
            .collect();
        super::output::OutputState::send_presentation_discarded(discarded);
        for (cb, count) in self.active_dmabuf_cbs.drain() {
            for _ in 0..count {
                self.deferred_close_cbs.push(cb);
            }
        }
        for cb in self.deferred_close_cbs.drain(..) {
            self.backend.close_color_buffer(cb);
        }
    }
}

smithay::delegate_dispatch2!(CompositorState);
