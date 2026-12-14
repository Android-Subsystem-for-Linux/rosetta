//! KMS server framebuffer table, atomic commit preparation, and flip lifecycle state machine.

use std::collections::{HashMap, VecDeque};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::Arc;
use std::time::Duration;

use log::warn;
use rustix::io::dup;
use tokio::io::unix::AsyncFd;
use tokio::time::{Instant, Sleep};

use crate::bridge::{
    DisplayBackend, FrameResult, ROSETTA_BLEND_NONE, ROSETTA_BLEND_PREMULTIPLIED,
    ROSETTA_COMPOSE_DEVICE, ROSETTA_LAYER_FLAG_DIRECT_SCANOUT, RosettaComposeLayer, ShmSource,
};
use crate::pixel::{PixelRect, is_opaque_fourcc, is_supported_fourcc};

use super::fence::{AcquireFence, classify_acquire_fence};
use super::protocol::*;
use super::seqpacket::send_packet;
use super::server::{ControlMsg, KmsDisplayConfig, KmsEvents};

const DUMB_RING_SLOTS: usize = 4;
const MODE_MATCH_TIMEOUT: Duration = Duration::from_millis(1_200);

struct OwnedBackendBuffer {
    backend: Arc<dyn DisplayBackend>,
    cb_handle: u32,
}

impl Drop for OwnedBackendBuffer {
    fn drop(&mut self) {
        self.backend.close_color_buffer(self.cb_handle);
    }
}

enum FbBacking {
    Dumb {
        memfd: OwnedFd,
        pitch: u32,
        offset: u32,
        ring: [Option<Arc<OwnedBackendBuffer>>; DUMB_RING_SLOTS],
        next_slot: usize,
    },
    External {
        buf: Arc<OwnedBackendBuffer>,
    },
}

struct KmsFb {
    width: u32,
    height: u32,
    fourcc: u32,
    backing: FbBacking,
}

#[derive(Clone)]
struct SavedPlaneSpec {
    plane_idx: u32,
    fb_id: u32,
    buf: Arc<OwnedBackendBuffer>,
    dst_left: i32,
    dst_top: i32,
    dst_right: i32,
    dst_bottom: i32,
    src_left: f32,
    src_top: f32,
    src_right: f32,
    src_bottom: f32,
    blend_mode: i32,
    alpha: f32,
    drm_fourcc: u32,
    flags: u32,
}

impl SavedPlaneSpec {
    fn to_layer(
        &self,
        damage_rect: Option<PixelRect>,
        acquire_fence: Option<OwnedFd>,
    ) -> RosettaComposeLayer {
        RosettaComposeLayer {
            plane_id: self.plane_idx,
            cb_handle: self.buf.cb_handle,
            compose_mode: ROSETTA_COMPOSE_DEVICE,
            dst_left: self.dst_left,
            dst_top: self.dst_top,
            dst_right: self.dst_right,
            dst_bottom: self.dst_bottom,
            src_left: self.src_left,
            src_top: self.src_top,
            src_right: self.src_right,
            src_bottom: self.src_bottom,
            blend_mode: self.blend_mode,
            alpha: self.alpha,
            color_r: 0,
            color_g: 0,
            color_b: 0,
            color_a: 0,
            transform: 0,
            drm_fourcc: self.drm_fourcc,
            dataspace: 0,
            hdr_metadata: Default::default(),
            damage_rect,
            flags: self.flags,
            acquire_fence,
        }
    }
}

pub(super) struct PreparedCommit {
    commit_id: u64,
    active: bool,
    layers: Vec<RosettaComposeLayer>,
    saved_planes: Vec<SavedPlaneSpec>,
    buffers: Vec<Arc<OwnedBackendBuffer>>,
}

struct InFlightCommit {
    seq: u64,
    commit_id: u64,
    saved_planes: Vec<SavedPlaneSpec>,
    buffers: Vec<Arc<OwnedBackendBuffer>>,
}

struct PacedCompletion {
    commit_id: Option<u64>,
    also_vblank: bool,
}

pub(super) struct ServerState {
    pub(super) backend: Arc<dyn DisplayBackend>,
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
    mode_match_deadline: Option<Instant>,
    next_frame_seq: u64,
    vblank_seq: u64,
    fbs: HashMap<u32, KmsFb>,
    current_displayed: Vec<Arc<OwnedBackendBuffer>>,
    /// Displaced buffers whose `OnCommit` fired before `OnComplete` released HWC references.
    pending_release: VecDeque<(u64, Vec<Arc<OwnedBackendBuffer>>)>,
    last_active_planes: Vec<SavedPlaneSpec>,
    in_flight: Option<InFlightCommit>,
    pub(super) pending_vblank_wait: bool,
    paced_completion: Option<PacedCompletion>,
    pub(super) ready_emitted: bool,
}

impl ServerState {
    pub(super) fn new(
        backend: Arc<dyn DisplayBackend>,
        events: Arc<dyn KmsEvents>,
        config: KmsDisplayConfig,
        formats: Vec<u32>,
    ) -> Self {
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
            current_displayed: Vec::new(),
            pending_release: VecDeque::new(),
            last_active_planes: Vec::new(),
            in_flight: None,
            pending_vblank_wait: false,
            paced_completion: None,
            ready_emitted: false,
        }
    }

    pub(super) fn has_paced_completion(&self) -> bool {
        self.paced_completion.is_some()
    }

    pub(super) fn mode_match_deadline(&self) -> Option<Instant> {
        self.mode_match_deadline
    }

    fn planes_match_config(&self, planes: &[SavedPlaneSpec]) -> bool {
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
        self.pending_vblank_wait = false;
        self.paced_completion = None;
        self.redraw_pending_since_attach = false;
        self.mode_match_deadline = None;
        self.set_surface_presented(false);
        self.set_kms_active(false);
    }

    pub(super) fn handle_add_fb(&mut self, req: AddFbRequest, mut fds: Vec<OwnedFd>) -> u32 {
        if req.fb_id == 0 || req.width == 0 || req.height == 0 {
            return libc::EINVAL as u32;
        }
        let backing = match req.buf_kind {
            KMS_BUF_KIND_DUMB => {
                if !is_supported_fourcc(req.fourcc) || fds.is_empty() {
                    return libc::EINVAL as u32;
                }
                FbBacking::Dumb {
                    memfd: fds.remove(0),
                    pitch: req.pitch,
                    offset: req.offset,
                    ring: std::array::from_fn(|_| None),
                    next_slot: 0,
                }
            }
            KMS_BUF_KIND_VIRTGPU_RES | KMS_BUF_KIND_VIDEO_FRAME => {
                if req.res_handle == 0 || !self.backend.open_color_buffer(req.res_handle) {
                    return libc::ENOENT as u32;
                }
                FbBacking::External {
                    buf: Arc::new(OwnedBackendBuffer {
                        backend: Arc::clone(&self.backend),
                        cb_handle: req.res_handle,
                    }),
                }
            }
            _ => return libc::EINVAL as u32,
        };
        self.fbs.insert(
            req.fb_id,
            KmsFb {
                width: req.width,
                height: req.height,
                fourcc: req.fourcc,
                backing,
            },
        );
        0
    }

    pub(super) fn handle_rm_fb(&mut self, fb_id: u32) -> u32 {
        if self.fbs.remove(&fb_id).is_some() {
            0
        } else {
            libc::ENOENT as u32
        }
    }

    fn acquire_fb_buffer(
        &mut self,
        fb_id: u32,
    ) -> Result<(Arc<OwnedBackendBuffer>, u32, u32, u32), u32> {
        let pinned_handles: Vec<u32> = self
            .current_displayed
            .iter()
            .map(|b| b.cb_handle)
            .chain(
                self.pending_release
                    .iter()
                    .flat_map(|(_, bufs)| bufs.iter().map(|b| b.cb_handle)),
            )
            .chain(
                self.in_flight
                    .iter()
                    .flat_map(|f| f.buffers.iter().map(|b| b.cb_handle)),
            )
            .collect();

        let Some(fb) = self.fbs.get_mut(&fb_id) else {
            return Err(libc::ENOENT as u32);
        };
        let (width, height, fourcc) = (fb.width, fb.height, fb.fourcc);
        match &mut fb.backing {
            FbBacking::External { buf } => Ok((Arc::clone(buf), width, height, fourcc)),
            FbBacking::Dumb {
                memfd,
                pitch,
                offset,
                ring,
                next_slot,
            } => {
                let slot_idx = pick_free_dumb_slot(ring, *next_slot, &pinned_handles);
                *next_slot = (slot_idx + 1) % DUMB_RING_SLOTS;
                if ring[slot_idx].is_none() {
                    let Some(cb) =
                        self.backend
                            .create_2d_buffer(width as i32, height as i32, fourcc)
                    else {
                        return Err(libc::ENOMEM as u32);
                    };
                    ring[slot_idx] = Some(Arc::new(OwnedBackendBuffer {
                        backend: Arc::clone(&self.backend),
                        cb_handle: cb,
                    }));
                }
                let buf = Arc::clone(ring[slot_idx].as_ref().expect("initialized above"));
                let rect = PixelRect {
                    x: 0,
                    y: 0,
                    width: width as usize,
                    height: height as usize,
                };
                let src = ShmSource::Fd {
                    fd: memfd.as_fd(),
                    base_offset: *offset as usize,
                    src_stride: *pitch as usize,
                };
                if let Err(err) = self.backend.upload_2d_buffer(buf.cb_handle, rect, src) {
                    warn!("KmsServer dumb FB upload failed for fb={fb_id}: {err:?}");
                    return Err(libc::EIO as u32);
                }
                Ok((buf, width, height, fourcc))
            }
        }
    }

    pub(super) fn prepare_atomic_commit(
        &mut self,
        req: AtomicCommitRequest,
        fds: &[OwnedFd],
    ) -> Result<(Option<PreparedCommit>, Vec<OwnedFd>), u32> {
        if (req.flags & KMS_COMMIT_FLAG_TEST_ONLY) != 0 {
            for plane in &req.planes {
                if plane.plane_idx as usize >= KMS_NUM_PLANES {
                    return Err(libc::EINVAL as u32);
                }
                if plane.fb_id != 0 && !self.fbs.contains_key(&plane.fb_id) {
                    return Err(libc::ENOENT as u32);
                }
            }
            return Ok((None, Vec::new()));
        }

        let mut planes = req.planes;
        planes.sort_by_key(|p| p.plane_idx);

        let mut layers = Vec::with_capacity(planes.len());
        let mut saved_planes = Vec::with_capacity(planes.len());
        let mut buffers = Vec::with_capacity(planes.len());
        let mut wait_fds = Vec::new();

        if req.active {
            for plane in &planes {
                if plane.plane_idx as usize >= KMS_NUM_PLANES {
                    return Err(libc::EINVAL as u32);
                }
                if plane.fb_id == 0 {
                    continue;
                }
                let (spec, damage_rect, sync_fence) =
                    self.build_plane_layer(plane, fds, &mut wait_fds)?;
                layers.push(spec.to_layer(damage_rect, sync_fence));
                buffers.push(Arc::clone(&spec.buf));
                saved_planes.push(spec);
            }
        }

        Ok((
            Some(PreparedCommit {
                commit_id: req.commit_id,
                active: req.active,
                layers,
                saved_planes,
                buffers,
            }),
            wait_fds,
        ))
    }

    fn build_plane_layer(
        &mut self,
        plane: &KmsWirePlane,
        fds: &[OwnedFd],
        wait_fds: &mut Vec<OwnedFd>,
    ) -> Result<(SavedPlaneSpec, Option<PixelRect>, Option<OwnedFd>), u32> {
        let is_dumb = matches!(
            self.fbs.get(&plane.fb_id).map(|f| &f.backing),
            Some(FbBacking::Dumb { .. })
        );
        let (buf, fb_w, fb_h, fourcc) = self.acquire_fb_buffer(plane.fb_id)?;
        let sync_fence = extract_plane_fence(plane.fence_idx, fds, wait_fds);
        let alpha = (plane.alpha.min(0xffff) as f32) / 65535.0;
        let blend_mode = if plane.plane_idx == 0
            || plane.blend_mode == KMS_BLEND_NONE
            || (is_opaque_fourcc(fourcc) && plane.alpha >= 0xffff)
        {
            ROSETTA_BLEND_NONE
        } else {
            ROSETTA_BLEND_PREMULTIPLIED
        };
        let damage_rect = if is_dumb {
            None
        } else {
            merge_damage_rects(&plane.damage, fb_w, fb_h)
        };
        let flags = if plane.plane_idx == 0 {
            ROSETTA_LAYER_FLAG_DIRECT_SCANOUT
        } else {
            0
        };
        let spec = SavedPlaneSpec {
            plane_idx: plane.plane_idx,
            fb_id: plane.fb_id,
            buf,
            dst_left: plane.crtc_x,
            dst_top: plane.crtc_y,
            dst_right: plane.crtc_x.saturating_add(plane.crtc_w as i32),
            dst_bottom: plane.crtc_y.saturating_add(plane.crtc_h as i32),
            src_left: (plane.src_x as f32) / 65536.0,
            src_top: (plane.src_y as f32) / 65536.0,
            src_right: ((u64::from(plane.src_x) + u64::from(plane.src_w)) as f32) / 65536.0,
            src_bottom: ((u64::from(plane.src_y) + u64::from(plane.src_h)) as f32) / 65536.0,
            blend_mode,
            alpha,
            drm_fourcc: fourcc,
            flags,
        };
        Ok((spec, damage_rect, sync_fence))
    }

    pub(super) fn handle_dirty_fb(&mut self, req: &DirtyFbRequest) -> u32 {
        if !self.fbs.contains_key(&req.fb_id) {
            return libc::ENOENT as u32;
        }
        let is_active = self.last_active_planes.iter().any(|p| p.fb_id == req.fb_id);
        if !is_active || !self.attached || self.in_flight.is_some() {
            return 0;
        }
        let Ok((new_buf, _, _, _)) = self.acquire_fb_buffer(req.fb_id) else {
            return libc::EIO as u32;
        };
        let mut new_displayed = Vec::with_capacity(self.last_active_planes.len());
        let mut layers = Vec::with_capacity(self.last_active_planes.len());
        for plane in &mut self.last_active_planes {
            if plane.fb_id == req.fb_id {
                plane.buf = Arc::clone(&new_buf);
            }
            new_displayed.push(Arc::clone(&plane.buf));
            layers.push(plane.to_layer(None, None));
        }
        self.current_displayed = new_displayed;
        self.backend.submit_scene(0, layers);
        0
    }

    pub(super) fn submit_prepared(
        &mut self,
        commit: PreparedCommit,
        pace_timer: &mut std::pin::Pin<&mut Sleep>,
    ) {
        self.set_kms_active(commit.active && !commit.layers.is_empty());

        if !self.attached || !commit.active || commit.layers.is_empty() {
            self.current_displayed = commit.buffers;
            self.last_active_planes = commit.saved_planes;
            if self.attached && (!commit.active || commit.layers.is_empty()) {
                self.backend.submit_scene(0, Vec::new());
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

        let seq = self.next_frame_seq;
        self.next_frame_seq = self.next_frame_seq.wrapping_add(1).max(1);
        self.in_flight = Some(InFlightCommit {
            seq,
            commit_id: commit.commit_id,
            saved_planes: commit.saved_planes,
            buffers: commit.buffers,
        });
        self.backend.submit_scene(seq, commit.layers);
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
        self.backend.submit_scene(0, layers);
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
        pace_timer
            .as_mut()
            .reset(Instant::now() + self.config.frame_period());
    }

    fn complete_in_flight(
        &mut self,
        seq: u64,
        vsync_time_ns: u64,
        present_fence: Option<&OwnedFd>,
        pin_replaced_until_presented: bool,
        conn: Option<&AsyncFd<OwnedFd>>,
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
            let _ = send_packet(c.get_ref().as_fd(), &pkt, &fds);
            if self.pending_vblank_wait {
                self.pending_vblank_wait = false;
                let vb = encode_event_vblank(self.vblank_seq, vsync_time_ns as i64);
                let _ = send_packet(c.get_ref().as_fd(), &vb, &[]);
            }
        }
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

    pub(super) fn handle_frame_result(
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
                    self.complete_in_flight(seq, vsync_time_ns, None, true, conn);
                }
            }
            FrameResult::Presented {
                seq,
                vsync_time_ns,
                present_fence,
                ..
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
                    );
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

    pub(super) fn handle_vblank(&mut self, vsync_ts_ns: u64, conn: Option<&AsyncFd<OwnedFd>>) {
        if !self.pending_vblank_wait {
            return;
        }
        self.pending_vblank_wait = false;
        self.vblank_seq = self.vblank_seq.wrapping_add(1);
        if let Some(c) = conn {
            let pkt = encode_event_vblank(self.vblank_seq, vsync_ts_ns as i64);
            let _ = send_packet(c.get_ref().as_fd(), &pkt, &[]);
        }
    }

    pub(super) fn fire_paced_completion(&mut self, conn: Option<&AsyncFd<OwnedFd>>) {
        let Some(paced) = self.paced_completion.take() else {
            return;
        };
        let ts = monotonic_time_ns() as i64;
        self.vblank_seq = self.vblank_seq.wrapping_add(1);
        if let Some(c) = conn {
            if let Some(commit_id) = paced.commit_id {
                let pkt = encode_event_flip_complete(commit_id, self.vblank_seq, ts);
                let _ = send_packet(c.get_ref().as_fd(), &pkt, &[]);
            }
            if paced.also_vblank || self.pending_vblank_wait {
                self.pending_vblank_wait = false;
                let pkt = encode_event_vblank(self.vblank_seq, ts);
                let _ = send_packet(c.get_ref().as_fd(), &pkt, &[]);
            }
        }
    }

    pub(super) fn handle_control(&mut self, msg: ControlMsg, conn: Option<&AsyncFd<OwnedFd>>) {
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
                self.attached = attached;
                self.redraw_pending_since_attach = false;
                self.set_surface_presented(false);
                if attached {
                    self.attach_min_seq = self.next_frame_seq;
                    let waiting_for_modeset = size_changed
                        || (!self.last_active_planes.is_empty()
                            && !self.planes_match_config(&self.last_active_planes));
                    if waiting_for_modeset {
                        self.mode_match_deadline = Some(Instant::now() + MODE_MATCH_TIMEOUT);
                    } else {
                        self.mode_match_deadline = None;
                        trigger_redraw = true;
                    }
                } else {
                    self.mode_match_deadline = None;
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
                self.attached = attached;
                self.redraw_pending_since_attach = false;
                self.set_surface_presented(false);
                if attached {
                    self.attach_min_seq = self.next_frame_seq;
                    if !self.last_active_planes.is_empty()
                        && !self.planes_match_config(&self.last_active_planes)
                    {
                        self.mode_match_deadline = Some(Instant::now() + MODE_MATCH_TIMEOUT);
                    } else {
                        self.mode_match_deadline = None;
                        trigger_redraw = true;
                    }
                } else {
                    self.mode_match_deadline = None;
                }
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
                let _ = send_packet(c.get_ref().as_fd(), &pkt, &[]);
            }
        }
        if trigger_redraw {
            self.resubmit_for_redraw();
        }
    }
}

fn extract_plane_fence(
    fence_idx: i32,
    fds: &[OwnedFd],
    wait_fds: &mut Vec<OwnedFd>,
) -> Option<OwnedFd> {
    if fence_idx < 0 {
        return None;
    }
    let raw_fd = fds.get(fence_idx as usize)?;
    let cloned = dup(raw_fd).ok()?;
    match classify_acquire_fence(cloned) {
        AcquireFence::SyncFile(sf) => Some(sf),
        AcquireFence::WaitFd(ev) => {
            wait_fds.push(ev);
            None
        }
    }
}

fn pick_free_dumb_slot(
    ring: &[Option<Arc<OwnedBackendBuffer>>; DUMB_RING_SLOTS],
    start: usize,
    pinned: &[u32],
) -> usize {
    for i in 0..DUMB_RING_SLOTS {
        let idx = (start + i) % DUMB_RING_SLOTS;
        match &ring[idx] {
            None => return idx,
            Some(buf) if !pinned.contains(&buf.cb_handle) => return idx,
            Some(_) => {}
        }
    }
    start % DUMB_RING_SLOTS
}

fn merge_damage_rects(rects: &[KmsWireRect], fb_w: u32, fb_h: u32) -> Option<PixelRect> {
    if rects.is_empty() || fb_w == 0 || fb_h == 0 {
        return None;
    }
    let w = fb_w as i32;
    let h = fb_h as i32;
    let mut merged: Option<PixelRect> = None;
    for r in rects {
        let x1 = r.x1.clamp(0, w);
        let y1 = r.y1.clamp(0, h);
        let x2 = r.x2.clamp(0, w);
        let y2 = r.y2.clamp(0, h);
        if x2 <= x1 || y2 <= y1 {
            continue;
        }
        let pr = PixelRect {
            x: x1 as usize,
            y: y1 as usize,
            width: (x2 - x1) as usize,
            height: (y2 - y1) as usize,
        };
        merged = Some(match merged {
            Some(acc) => acc.union(pr),
            None => pr,
        });
    }
    merged
}

fn monotonic_time_ns() -> u64 {
    let ts = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    (ts.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(ts.tv_nsec as u64)
}
