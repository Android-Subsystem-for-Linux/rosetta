//! KMS server display configuration, hotplug, and flip lifecycle state machine.

use std::collections::{HashMap, HashSet, VecDeque};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::unix::AsyncFd;
use tokio::time::{Instant, Sleep};

use crate::bridge::{FrameResult, GraphicsBackend};
use crate::util::monotonic_time_ns;
use asl_media::async_seqpacket::send_packet_async;

use super::fb::{KmsFb, OwnedBackendBuffer, PreparedCommit, SavedPlaneSpec};
use super::protocol::*;
use super::server::{ControlMsg, KmsDisplayConfig, KmsEvents};

const MODE_MATCH_TIMEOUT: Duration = Duration::from_millis(1_200);

pub(super) struct InFlightCommit {
    pub(super) seq: u64,
    pub(super) commit_id: u64,
    pub(super) saved_planes: Vec<SavedPlaneSpec>,
    pub(super) buffers: Vec<Arc<OwnedBackendBuffer>>,
}

struct PacedCompletion {
    commit_id: Option<u64>,
    also_vblank: bool,
}

const DETACHED_PACE_PERIOD: Duration = Duration::from_millis(250);

pub(super) struct ServerState {
    pub(super) backend: Arc<dyn GraphicsBackend>,
    pub(super) events: Arc<dyn KmsEvents>,
    config: KmsDisplayConfig,
    formats: Vec<u32>,
    generation: u32,
    pub(super) attached: bool,
    output_manager_active: bool,
    kms_active: bool,
    surface_presented: bool,
    attach_min_seq: u64,
    redraw_pending_since_attach: bool,
    pub(super) mode_match_deadline: Option<Instant>,
    next_frame_seq: u64,
    vblank_seq: u64,
    pub(super) fbs: HashMap<u32, KmsFb>,
    pub(super) imported_ext_handles: HashSet<u32>,
    pub(super) current_displayed: Vec<Arc<OwnedBackendBuffer>>,
    /// Displaced buffers whose `OnCommit` (or `DIRTY_FB`) fired before `OnComplete` released HWC references.
    pub(super) pending_release: VecDeque<(u64, Vec<Arc<OwnedBackendBuffer>>)>,
    pub(super) last_active_planes: Vec<SavedPlaneSpec>,
    pub(super) last_active_kms_size: (u32, u32),
    pub(super) in_flight: Option<InFlightCommit>,
    pub(super) vblank_wait_target_seq: Option<u64>,
    paced_completion: Option<PacedCompletion>,
    pub(super) ready_emitted: bool,
}

impl ServerState {
    pub(super) fn new(
        backend: Arc<dyn GraphicsBackend>,
        events: Arc<dyn KmsEvents>,
        config: KmsDisplayConfig,
        formats: Vec<u32>,
    ) -> Self {
        let initial_kms_size = (config.width.max(1), config.height.max(1));
        Self {
            backend,
            events,
            config,
            formats,
            generation: 1,
            attached: false,
            output_manager_active: false,
            kms_active: false,
            surface_presented: false,
            attach_min_seq: 1,
            redraw_pending_since_attach: false,
            mode_match_deadline: None,
            next_frame_seq: 1,
            vblank_seq: 0,
            fbs: HashMap::new(),
            imported_ext_handles: HashSet::new(),
            current_displayed: Vec::new(),
            pending_release: VecDeque::new(),
            last_active_planes: Vec::new(),
            last_active_kms_size: initial_kms_size,
            in_flight: None,
            vblank_wait_target_seq: None,
            paced_completion: None,
            ready_emitted: false,
        }
    }

    pub(super) fn alloc_frame_seq(&mut self) -> u64 {
        let seq = self.next_frame_seq;
        self.next_frame_seq = self.next_frame_seq.wrapping_add(1).max(1);
        seq
    }

    pub(super) fn has_paced_completion(&self) -> bool {
        self.paced_completion.is_some()
    }

    pub(super) fn mode_match_deadline(&self) -> Option<Instant> {
        self.mode_match_deadline
    }

    pub(super) fn planes_match_config(&self, planes: &[SavedPlaneSpec]) -> bool {
        let Some(primary) = planes.iter().find(|p| p.plane_idx == 0) else {
            return true;
        };
        let dst_w = primary.dst_right.saturating_sub(primary.dst_left);
        let dst_h = primary.dst_bottom.saturating_sub(primary.dst_top);
        dst_w == self.config.width as i32 && dst_h == self.config.height as i32
    }

    pub(super) fn on_mode_match_timeout(&mut self) {
        if self.mode_match_deadline.take().is_some() {
            self.resubmit_for_redraw();
        }
    }

    pub(super) fn display_info(&self) -> KmsDisplayInfo {
        let (mm_width, mm_height) = self.config.effective_mm();
        KmsDisplayInfo {
            width: self.config.width.max(1),
            height: self.config.height.max(1),
            refresh_mhz: self.config.refresh_mhz.max(1_000),
            mm_width,
            mm_height,
            generation: self.generation,
            attached: self.attached,
            output_manager_active: self.output_manager_active,
            formats: self.formats.clone(),
        }
    }

    fn set_kms_active(&mut self, active: bool) {
        if self.kms_active != active {
            self.kms_active = active;
            self.events.on_kms_active(active);
        }
    }

    fn set_surface_presented(&mut self, presented: bool) {
        if self.surface_presented != presented {
            self.surface_presented = presented;
            self.events.on_surface_presented(presented);
        }
    }

    pub(super) fn reset_client_state(&mut self) {
        self.fbs.clear();
        self.current_displayed.clear();
        self.pending_release.clear();
        self.last_active_planes.clear();
        self.in_flight = None;
        for cb_handle in self.imported_ext_handles.drain() {
            let _ = self.backend.release_external_ahb(cb_handle);
        }
        self.vblank_wait_target_seq = None;
        self.paced_completion = None;
        self.redraw_pending_since_attach = false;
        self.mode_match_deadline = None;
        self.set_surface_presented(false);
        self.set_kms_active(false);
    }

    pub(super) fn submit_prepared(
        &mut self,
        commit: PreparedCommit,
        pace_timer: &mut std::pin::Pin<&mut Sleep>,
    ) {
        self.set_kms_active(commit.active && !commit.layers.is_empty());

        let (kms_w, kms_h) = (self.config.width.max(1), self.config.height.max(1));
        if !self.attached || !commit.active || commit.layers.is_empty() {
            self.current_displayed = commit.buffers;
            self.last_active_planes = commit.saved_planes;
            self.last_active_kms_size = (kms_w, kms_h);
            if self.attached && (!commit.active || commit.layers.is_empty()) {
                self.backend.submit_scene(0, kms_w, kms_h, Vec::new());
            }
            self.arm_paced_completion(Some(commit.commit_id), false, pace_timer);
            return;
        }

        if let Some(deadline) = self.mode_match_deadline {
            if self.planes_match_config(&commit.saved_planes) {
                self.mode_match_deadline = None;
            } else if Instant::now() < deadline {
                self.current_displayed = commit.buffers;
                self.last_active_planes = commit.saved_planes;
                self.arm_paced_completion(Some(commit.commit_id), false, pace_timer);
                return;
            } else {
                self.mode_match_deadline = None;
            }
        }

        if let Some(prev) = self.in_flight.take()
            && !prev.buffers.is_empty()
        {
            self.pending_release.push_back((prev.seq, prev.buffers));
        }
        let seq = self.alloc_frame_seq();
        self.last_active_kms_size = (kms_w, kms_h);
        self.in_flight = Some(InFlightCommit {
            seq,
            commit_id: commit.commit_id,
            saved_planes: commit.saved_planes,
            buffers: commit.buffers,
        });
        self.backend.submit_scene(seq, kms_w, kms_h, commit.layers);
    }

    pub(super) fn resubmit_for_redraw(&mut self) {
        if !self.attached || self.in_flight.is_some() || self.last_active_planes.is_empty() {
            return;
        }
        if let Some(deadline) = self.mode_match_deadline {
            if self.planes_match_config(&self.last_active_planes) || Instant::now() >= deadline {
                self.mode_match_deadline = None;
            } else {
                return;
            }
        }
        self.redraw_pending_since_attach = true;
        let layers = self
            .last_active_planes
            .iter()
            .map(|p| p.to_layer(None, None))
            .collect();
        let (kms_w, kms_h) = self.last_active_kms_size;
        self.backend.submit_scene(0, kms_w, kms_h, layers);
    }

    pub(super) fn arm_paced_completion(
        &mut self,
        commit_id: Option<u64>,
        also_vblank: bool,
        pace_timer: &mut std::pin::Pin<&mut Sleep>,
    ) {
        let entry = self.paced_completion.get_or_insert(PacedCompletion {
            commit_id: None,
            also_vblank: false,
        });
        if let Some(cid) = commit_id {
            entry.commit_id = Some(cid);
        }
        if also_vblank {
            entry.also_vblank = true;
        }
        let delay = if self.attached {
            self.config.frame_period()
        } else {
            DETACHED_PACE_PERIOD.max(self.config.frame_period())
        };
        pace_timer.as_mut().reset(Instant::now() + delay);
    }

    pub(super) fn request_vblank_until(
        &mut self,
        target_seq: u64,
        pace_timer: &mut std::pin::Pin<&mut Sleep>,
    ) {
        let next = self.vblank_seq.saturating_add(1);
        let max_goal = self.vblank_seq.saturating_add(240);
        let goal = target_seq.clamp(next, max_goal);
        self.vblank_wait_target_seq = Some(
            self.vblank_wait_target_seq
                .map_or(goal, |prev| prev.max(goal)),
        );
        if self.attached {
            self.backend.request_vblank();
        } else {
            self.arm_paced_completion(None, true, pace_timer);
        }
    }

    async fn emit_vblank_if_waiting(
        &mut self,
        ts_ns: i64,
        force_emit: bool,
        conn: Option<&AsyncFd<OwnedFd>>,
        pace_timer: &mut std::pin::Pin<&mut Sleep>,
    ) {
        let target = self.vblank_wait_target_seq;
        if !force_emit && target.is_none() {
            return;
        }
        if let Some(c) = conn {
            let vb = encode_event_vblank(self.vblank_seq, ts_ns);
            let _ = send_packet_async(c, &vb, &[]).await;
        }
        if let Some(goal) = target {
            if self.vblank_seq < goal {
                if self.attached {
                    self.backend.request_vblank();
                } else {
                    self.arm_paced_completion(None, true, pace_timer);
                }
            } else {
                self.vblank_wait_target_seq = None;
            }
        }
    }

    async fn complete_in_flight(
        &mut self,
        seq: u64,
        vsync_time_ns: u64,
        present_fence: Option<&OwnedFd>,
        pin_replaced_until_presented: bool,
        conn: Option<&AsyncFd<OwnedFd>>,
        pace_timer: &mut std::pin::Pin<&mut Sleep>,
    ) {
        let Some(in_flight) = self.in_flight.take() else {
            return;
        };
        if in_flight.seq != seq {
            self.in_flight = Some(in_flight);
            return;
        }
        let displaced = std::mem::replace(&mut self.current_displayed, in_flight.buffers);
        if pin_replaced_until_presented && !displaced.is_empty() {
            self.pending_release.push_back((seq, displaced));
        }
        self.last_active_planes = in_flight.saved_planes;
        self.vblank_seq = self.vblank_seq.wrapping_add(1);
        if let Some(c) = conn {
            let pkt = encode_event_flip_complete(
                in_flight.commit_id,
                self.vblank_seq,
                vsync_time_ns as i64,
            );
            let fds: Vec<_> = present_fence.into_iter().map(OwnedFd::as_fd).collect();
            let _ = send_packet_async(c, &pkt, &fds).await;
        }
        self.emit_vblank_if_waiting(vsync_time_ns as i64, false, conn, pace_timer)
            .await;
    }

    fn drain_pending_release(&mut self, up_to_seq: u64) {
        while self
            .pending_release
            .front()
            .is_some_and(|(s, _)| *s <= up_to_seq)
        {
            self.pending_release.pop_front();
        }
    }

    fn maybe_mark_surface_presented(&mut self, seq: u64) {
        if !self.attached || self.surface_presented {
            return;
        }
        let is_redraw = seq == 0 && self.redraw_pending_since_attach;
        let is_new_frame = seq != 0 && seq >= self.attach_min_seq;
        if is_redraw || is_new_frame {
            self.set_surface_presented(true);
        }
    }

    pub(super) async fn handle_frame_result(
        &mut self,
        res: FrameResult,
        conn: Option<&AsyncFd<OwnedFd>>,
        pace_timer: &mut std::pin::Pin<&mut Sleep>,
    ) {
        match res {
            FrameResult::Submitted { .. } => {}
            FrameResult::Committed { seq, vsync_time_ns } => {
                self.maybe_mark_surface_presented(seq);
                if seq != 0 {
                    self.complete_in_flight(seq, vsync_time_ns, None, true, conn, pace_timer)
                        .await;
                }
            }
            FrameResult::Presented {
                seq,
                vsync_time_ns,
                present_fence,
            } => {
                self.maybe_mark_surface_presented(seq);
                if seq != 0 {
                    self.drain_pending_release(seq);
                    self.complete_in_flight(
                        seq,
                        vsync_time_ns,
                        present_fence.as_ref(),
                        false,
                        conn,
                        pace_timer,
                    )
                    .await;
                }
            }
            FrameResult::Discarded { seq } => {
                if seq == 0 {
                    return;
                }
                self.drain_pending_release(seq);
                let Some(in_flight) = self.in_flight.take() else {
                    return;
                };
                if in_flight.seq != seq {
                    self.in_flight = Some(in_flight);
                    return;
                }
                self.current_displayed = in_flight.buffers;
                self.last_active_planes = in_flight.saved_planes;
                self.arm_paced_completion(Some(in_flight.commit_id), false, pace_timer);
            }
        }
    }

    pub(super) async fn handle_vblank(
        &mut self,
        vsync_ts_ns: u64,
        conn: Option<&AsyncFd<OwnedFd>>,
        pace_timer: &mut std::pin::Pin<&mut Sleep>,
    ) {
        if self.vblank_wait_target_seq.is_none() {
            return;
        }
        self.vblank_seq = self.vblank_seq.wrapping_add(1);
        self.emit_vblank_if_waiting(vsync_ts_ns as i64, false, conn, pace_timer)
            .await;
    }

    pub(super) async fn fire_paced_completion(
        &mut self,
        conn: Option<&AsyncFd<OwnedFd>>,
        pace_timer: &mut std::pin::Pin<&mut Sleep>,
    ) {
        let Some(paced) = self.paced_completion.take() else {
            return;
        };
        let ts = monotonic_time_ns() as i64;
        self.vblank_seq = self.vblank_seq.wrapping_add(1);
        if let Some(c) = conn
            && let Some(commit_id) = paced.commit_id
        {
            let pkt = encode_event_flip_complete(commit_id, self.vblank_seq, ts);
            let _ = send_packet_async(c, &pkt, &[]).await;
        }
        self.emit_vblank_if_waiting(ts, paced.also_vblank, conn, pace_timer)
            .await;
    }

    fn apply_attached(
        &mut self,
        attached: bool,
        force_mode_wait: bool,
        pace_timer: &mut std::pin::Pin<&mut Sleep>,
    ) -> bool {
        self.attached = attached;
        self.redraw_pending_since_attach = false;
        self.set_surface_presented(false);
        if attached {
            if self.paced_completion.is_some() {
                pace_timer.as_mut().reset(Instant::now());
            }
            self.attach_min_seq = self.next_frame_seq;
            let waiting_for_modeset = force_mode_wait
                || (!self.last_active_planes.is_empty()
                    && !self.planes_match_config(&self.last_active_planes));
            if waiting_for_modeset {
                self.mode_match_deadline = Some(Instant::now() + MODE_MATCH_TIMEOUT);
                false
            } else {
                self.mode_match_deadline = None;
                true
            }
        } else {
            self.mode_match_deadline = None;
            if self.vblank_wait_target_seq.is_some() {
                self.arm_paced_completion(None, true, pace_timer);
            }
            false
        }
    }

    pub(super) async fn handle_control(
        &mut self,
        msg: ControlMsg,
        conn: Option<&AsyncFd<OwnedFd>>,
        pace_timer: &mut std::pin::Pin<&mut Sleep>,
    ) {
        let mut trigger_redraw = false;
        let changed = match msg {
            ControlMsg::Configure { config, attached } => {
                let size_changed =
                    self.config.width != config.width || self.config.height != config.height;
                let diff = size_changed
                    || self.config.refresh_mhz != config.refresh_mhz
                    || (self.config.scale - config.scale).abs() > f32::EPSILON
                    || self.attached != attached;
                self.config = config;
                trigger_redraw = self.apply_attached(attached, size_changed, pace_timer);
                diff
            }
            ControlMsg::ConfigureDisplay(config) => {
                let size_changed =
                    self.config.width != config.width || self.config.height != config.height;
                let diff = size_changed
                    || self.config.refresh_mhz != config.refresh_mhz
                    || (self.config.scale - config.scale).abs() > f32::EPSILON;
                self.config = config;
                if self.attached && size_changed {
                    self.mode_match_deadline = if !self.last_active_planes.is_empty()
                        && self.planes_match_config(&self.last_active_planes)
                    {
                        None
                    } else {
                        Some(Instant::now() + MODE_MATCH_TIMEOUT)
                    };
                }
                diff
            }
            ControlMsg::UpdateScale(scale) => {
                let s = if scale > 0.0 { scale } else { 1.0 };
                let diff = (self.config.scale - s).abs() > f32::EPSILON;
                self.config.scale = s;
                diff
            }
            ControlMsg::UpdateMetrics {
                refresh_mhz,
                phys_width_mm,
                phys_height_mm,
            } => {
                let diff = if refresh_mhz >= 1_000 && self.config.refresh_mhz != refresh_mhz {
                    self.config.refresh_mhz = refresh_mhz;
                    true
                } else {
                    false
                };
                if phys_width_mm > 0 {
                    self.config.phys_width_mm = phys_width_mm;
                }
                if phys_height_mm > 0 {
                    self.config.phys_height_mm = phys_height_mm;
                }
                diff
            }
            ControlMsg::SetAttached(attached) => {
                let diff = self.attached != attached;
                trigger_redraw = self.apply_attached(attached, false, pace_timer);
                diff
            }
            ControlMsg::SetOutputManagerActive(active) => {
                self.output_manager_active = active;
                false
            }
        };
        if changed {
            self.generation = self.generation.wrapping_add(1);
            if let Some(c) = conn {
                let pkt = encode_event_display_changed(&self.display_info());
                let _ = send_packet_async(c, &pkt, &[]).await;
            }
        }
        if trigger_redraw {
            self.resubmit_for_redraw();
        }
    }
}
