//! Framebuffer backing table, dumb-FB ring upload, and atomic commit plane preparation for `KmsServer`.

use std::os::fd::{AsFd, OwnedFd};
use std::sync::Arc;

use log::warn;
use rustix::io::fcntl_dupfd_cloexec;
use tokio::time::Instant;

use crate::bridge::{
    ASL_BLEND_NONE, ASL_BLEND_PREMULTIPLIED, AslComposeLayer, GraphicsBackend, ShmFdSource,
};
use crate::pixel::{PixelRect, is_opaque_fourcc, is_supported_fourcc};

use super::fence::{AcquireFence, classify_acquire_fence};
use super::protocol::*;
use super::state::ServerState;

const DUMB_RING_SLOTS: usize = 4;

pub(super) struct OwnedBackendBuffer {
    pub(super) backend: Arc<dyn GraphicsBackend>,
    pub(super) cb_handle: u32,
}

impl Drop for OwnedBackendBuffer {
    fn drop(&mut self) {
        self.backend.close_color_buffer(self.cb_handle);
    }
}

pub(super) struct DumbSlot {
    pub(super) buf: Arc<OwnedBackendBuffer>,
    /// Union of FB regions modified in `memfd` since this AHB slot was last uploaded.
    /// `None` means the slot matches `memfd`.
    pub(super) pending_damage: Option<PixelRect>,
}

pub(super) enum FbBacking {
    Dumb {
        memfd: OwnedFd,
        pitch: u32,
        offset: u32,
        ring: Box<[Option<DumbSlot>; DUMB_RING_SLOTS]>,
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
}

impl SavedPlaneSpec {
    pub(super) fn to_layer(
        &self,
        damage_rect: Option<PixelRect>,
        acquire_fence: Option<OwnedFd>,
    ) -> AslComposeLayer {
        AslComposeLayer {
            plane_id: self.plane_idx,
            cb_handle: self.buf.cb_handle,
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
            drm_fourcc: self.drm_fourcc,
            dataspace: 0,
            damage_rect,
            acquire_fence,
        }
    }
}

pub(super) struct PreparedCommit {
    pub(super) commit_id: u64,
    pub(super) active: bool,
    pub(super) layers: Vec<AslComposeLayer>,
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
                    ring: Box::new(std::array::from_fn(|_| None)),
                    next_slot: 0,
                }
            }
            KMS_BUF_KIND_VIRTGPU_RES | KMS_BUF_KIND_EXTERNAL_AHB => {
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

    fn pinned_handles(&self) -> Vec<u32> {
        self.current_displayed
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
            .collect()
    }

    fn acquire_fb_buffer(
        &mut self,
        fb_id: u32,
        new_damage: Option<PixelRect>,
    ) -> Result<(Arc<OwnedBackendBuffer>, u32, u32, u32), u32> {
        let Some(fb) = self.fbs.get(&fb_id) else {
            return Err(libc::ENOENT as u32);
        };
        let pinned_handles =
            matches!(fb.backing, FbBacking::Dumb { .. }).then(|| self.pinned_handles());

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
                if let Some(dmg) = new_damage {
                    mark_dumb_ring_dirty(ring, dmg);
                }
                let pinned = pinned_handles.as_deref().unwrap_or(&[]);
                let slot_idx = pick_free_dumb_slot(ring, *next_slot, pinned);
                *next_slot = (slot_idx + 1) % DUMB_RING_SLOTS;
                if ring[slot_idx].is_none() {
                    let Some(cb) =
                        self.backend
                            .create_2d_buffer(width as i32, height as i32, fourcc)
                    else {
                        return Err(libc::ENOMEM as u32);
                    };
                    ring[slot_idx] = Some(DumbSlot {
                        buf: Arc::new(OwnedBackendBuffer {
                            backend: Arc::clone(&self.backend),
                            cb_handle: cb,
                        }),
                        pending_damage: Some(full_fb_rect(width, height)),
                    });
                }
                let slot = ring[slot_idx].as_mut().expect("initialized above");
                if let Some(rect) = slot.pending_damage {
                    let src = ShmFdSource {
                        fd: memfd.as_fd(),
                        base_offset: *offset as usize,
                        src_stride: *pitch as usize,
                    };
                    if let Err(err) = self.backend.upload_2d_buffer(slot.buf.cb_handle, rect, src) {
                        warn!("KmsServer dumb FB upload failed for fb={fb_id}: {err:?}");
                        return Err(libc::EIO as u32);
                    }
                    slot.pending_damage = None;
                }
                Ok((Arc::clone(&slot.buf), width, height, fourcc))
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
        let Some(fb) = self.fbs.get(&plane.fb_id) else {
            return Err(libc::ENOENT as u32);
        };
        let (fb_w, fb_h) = (fb.width, fb.height);
        let full = full_fb_rect(fb_w, fb_h);
        let is_dumb = matches!(fb.backing, FbBacking::Dumb { .. });

        // `FB_DAMAGE_CLIPS` is relative to the previous framebuffer on this plane; only treat it
        // as an incremental delta for a dumb FB when the exact same `fb_id` is currently displayed
        // with no in-flight commit changing it.
        let prev_cb_if_same_fb = (is_dumb && self.in_flight.is_none() && !plane.damage.is_empty())
            .then(|| {
                self.last_active_planes
                    .iter()
                    .find(|p| p.plane_idx == plane.plane_idx && p.fb_id == plane.fb_id)
                    .map(|p| p.buf.cb_handle)
            })
            .flatten();

        let (dumb_new_damage, damage_rect) = if !is_dumb {
            (None, merge_damage_rects(&plane.damage, fb_w, fb_h))
        } else if let Some(prev_cb) = prev_cb_if_same_fb {
            let delta = merge_damage_rects(&plane.damage, fb_w, fb_h);
            let prior = self.displayed_dumb_damage(plane.fb_id, prev_cb);
            let surface_dmg = match (prior, delta) {
                (Some(a), Some(b)) => Some(a.union(b)),
                (a, b) => a.or(b),
            }
            .filter(|&r| r != full);
            (delta, surface_dmg)
        } else {
            (Some(full), None)
        };

        let (buf, _, _, fourcc) = self.acquire_fb_buffer(plane.fb_id, dumb_new_damage)?;
        let sync_fence = extract_plane_fence(plane.fence_idx, fds, wait_fds);
        let alpha = (plane.alpha.min(0xffff) as f32) / 65535.0;
        let blend_mode = if plane.plane_idx == 0
            || plane.blend_mode == KMS_BLEND_NONE
            || (is_opaque_fourcc(fourcc) && plane.alpha >= 0xffff)
        {
            ASL_BLEND_NONE
        } else {
            ASL_BLEND_PREMULTIPLIED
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
        };
        Ok((spec, damage_rect, sync_fence))
    }

    fn displayed_dumb_damage(&self, fb_id: u32, cb_handle: u32) -> Option<PixelRect> {
        let FbBacking::Dumb { ring, .. } = &self.fbs.get(&fb_id)?.backing else {
            return None;
        };
        ring.iter()
            .flatten()
            .find(|s| s.buf.cb_handle == cb_handle)
            .and_then(|s| s.pending_damage)
    }

    pub(super) fn handle_dirty_fb(&mut self, req: &DirtyFbRequest) -> u32 {
        let Some(fb) = self.fbs.get_mut(&req.fb_id) else {
            return libc::ENOENT as u32;
        };
        let full = full_fb_rect(fb.width, fb.height);
        let requested_damage = if req.rects.is_empty() {
            Some(full)
        } else {
            merge_damage_rects(&req.rects, fb.width, fb.height)
        };
        let Some(dirty_rect) = requested_damage else {
            return 0;
        };

        // Accumulate into every allocated dumb-ring slot BEFORE checking attach/in-flight state
        // so skipped `DIRTY_FB` calls never lose modified pixels on subsequent uploads.
        let is_dumb = if let FbBacking::Dumb { ring, .. } = &mut fb.backing {
            mark_dumb_ring_dirty(ring, dirty_rect);
            true
        } else {
            false
        };

        let is_active = self.last_active_planes.iter().any(|p| p.fb_id == req.fb_id);
        if !is_active || !self.attached || self.in_flight.is_some() {
            return 0;
        }
        if let Some(deadline) = self.mode_match_deadline {
            if self.planes_match_config(&self.last_active_planes) || Instant::now() >= deadline {
                self.mode_match_deadline = None;
            } else {
                return 0;
            }
        }

        // For dumb FBs, the currently displayed slot's `pending_damage` (already including
        // `dirty_rect`) is the exact union of pixels changed since SurfaceFlinger's last frame.
        let plane_damages: Vec<Option<PixelRect>> = self
            .last_active_planes
            .iter()
            .map(|p| {
                if p.fb_id != req.fb_id {
                    None
                } else if is_dumb {
                    self.displayed_dumb_damage(req.fb_id, p.buf.cb_handle)
                        .filter(|&r| r != full)
                } else {
                    (dirty_rect != full).then_some(dirty_rect)
                }
            })
            .collect();

        let Ok((new_buf, _, _, _)) = self.acquire_fb_buffer(req.fb_id, None) else {
            return libc::EIO as u32;
        };
        let mut new_displayed = Vec::with_capacity(self.last_active_planes.len());
        let mut layers = Vec::with_capacity(self.last_active_planes.len());
        for (plane, dmg) in self.last_active_planes.iter_mut().zip(plane_damages) {
            if plane.fb_id == req.fb_id {
                plane.buf = Arc::clone(&new_buf);
            }
            new_displayed.push(Arc::clone(&plane.buf));
            layers.push(plane.to_layer(dmg, None));
        }
        let seq = self.alloc_frame_seq();
        let displaced = std::mem::replace(&mut self.current_displayed, new_displayed);
        if !displaced.is_empty() {
            self.pending_release.push_back((seq, displaced));
        }
        let (kms_w, kms_h) = self.last_active_kms_size;
        self.backend.submit_scene(seq, kms_w, kms_h, layers);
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

fn full_fb_rect(width: u32, height: u32) -> PixelRect {
    PixelRect {
        x: 0,
        y: 0,
        width: width as usize,
        height: height as usize,
    }
}

fn mark_dumb_ring_dirty(ring: &mut [Option<DumbSlot>; DUMB_RING_SLOTS], damage: PixelRect) {
    for slot in ring.iter_mut().flatten() {
        slot.pending_damage = Some(match slot.pending_damage {
            Some(prev) => prev.union(damage),
            None => damage,
        });
    }
}

fn pick_free_dumb_slot(
    ring: &[Option<DumbSlot>; DUMB_RING_SLOTS],
    start: usize,
    pinned: &[u32],
) -> usize {
    let mut best_allocated: Option<(usize, usize)> = None;
    let mut first_empty: Option<usize> = None;
    for i in 0..DUMB_RING_SLOTS {
        let idx = (start + i) % DUMB_RING_SLOTS;
        match &ring[idx] {
            Some(slot) if !pinned.contains(&slot.buf.cb_handle) => {
                let area = slot
                    .pending_damage
                    .map_or(0, |r| r.width.saturating_mul(r.height));
                if best_allocated.is_none_or(|(_, best)| area < best) {
                    best_allocated = Some((idx, area));
                }
            }
            None if first_empty.is_none() => first_empty = Some(idx),
            _ => {}
        }
    }
    if let Some((idx, _)) = best_allocated {
        return idx;
    }
    if let Some(idx) = first_empty {
        return idx;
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
