//! Framebuffer backing table, dumb-FB ring upload, and atomic commit plane preparation for `KmsServer`.

use std::os::fd::{AsFd, OwnedFd};
use std::sync::Arc;

use log::warn;
use rustix::io::fcntl_dupfd_cloexec;

use crate::bridge::{
    DisplayBackend, ROSETTA_BLEND_NONE, ROSETTA_BLEND_PREMULTIPLIED, ROSETTA_COMPOSE_DEVICE,
    ROSETTA_LAYER_FLAG_DIRECT_SCANOUT, RosettaComposeLayer, ShmSource,
};
use crate::pixel::{PixelRect, is_opaque_fourcc, is_supported_fourcc};

use super::fence::{AcquireFence, classify_acquire_fence};
use super::protocol::*;
use super::state::ServerState;

const DUMB_RING_SLOTS: usize = 4;

pub(super) struct OwnedBackendBuffer {
    pub(super) backend: Arc<dyn DisplayBackend>,
    pub(super) cb_handle: u32,
}

impl Drop for OwnedBackendBuffer {
    fn drop(&mut self) {
        self.backend.close_color_buffer(self.cb_handle);
    }
}

pub(super) enum FbBacking {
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

pub(super) struct KmsFb {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) fourcc: u32,
    pub(super) backing: FbBacking,
}

#[derive(Clone)]
pub(super) struct SavedPlaneSpec {
    pub(super) plane_idx: u32,
    pub(super) fb_id: u32,
    pub(super) buf: Arc<OwnedBackendBuffer>,
    pub(super) dst_left: i32,
    pub(super) dst_top: i32,
    pub(super) dst_right: i32,
    pub(super) dst_bottom: i32,
    pub(super) src_left: f32,
    pub(super) src_top: f32,
    pub(super) src_right: f32,
    pub(super) src_bottom: f32,
    pub(super) blend_mode: i32,
    pub(super) alpha: f32,
    pub(super) drm_fourcc: u32,
    pub(super) flags: u32,
}

impl SavedPlaneSpec {
    pub(super) fn to_layer(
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
    pub(super) commit_id: u64,
    pub(super) active: bool,
    pub(super) layers: Vec<RosettaComposeLayer>,
    pub(super) saved_planes: Vec<SavedPlaneSpec>,
    pub(super) buffers: Vec<Arc<OwnedBackendBuffer>>,
}

impl ServerState {
    pub(super) fn handle_add_fb(&mut self, req: AddFbRequest, mut fds: Vec<OwnedFd>) -> u32 {
        const MAX_DUMB_DIM: u32 = 16_384;
        const MAX_DUMB_STRIDE: u32 = 64 * 1024;
        if req.fb_id == 0 || req.width == 0 || req.height == 0 {
            return libc::EINVAL as u32;
        }
        let backing = match req.buf_kind {
            KMS_BUF_KIND_DUMB => {
                if !is_supported_fourcc(req.fourcc) || fds.is_empty() {
                    return libc::EINVAL as u32;
                }
                let Some(min_pitch) = req.width.checked_mul(4) else {
                    return libc::EINVAL as u32;
                };
                if req.width > MAX_DUMB_DIM
                    || req.height > MAX_DUMB_DIM
                    || req.pitch < min_pitch
                    || req.pitch > MAX_DUMB_STRIDE
                    || (req.pitch as u64)
                        .checked_mul(req.height as u64)
                        .and_then(|bytes| bytes.checked_add(req.offset as u64))
                        .is_none()
                {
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
        let seq = self.alloc_frame_seq();
        let displaced = std::mem::replace(&mut self.current_displayed, new_displayed);
        if !displaced.is_empty() {
            self.pending_release.push_back((seq, displaced));
        }
        self.backend.submit_scene(seq, layers);
        0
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
    let cloned = fcntl_dupfd_cloexec(raw_fd, 0).ok()?;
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
