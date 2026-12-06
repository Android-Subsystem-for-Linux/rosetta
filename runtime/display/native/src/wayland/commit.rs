//! Async FIFO `wp_linux_drm_syncobj_v1` acquire-point scheduling, SIGBUS-safe 2D `wl_shm`
//! uploads, and 3D `dmabuf` deferred buffer release tracking for `wl_surface.commit`.

use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::Arc;

use calloop::generic::Generic;
use calloop::{Interest, Mode, PostAction};
use log::warn;
use wayland_server::{Resource, protocol::wl_shm};

use crate::pixel::{PixelRect, is_opaque_fourcc, pack_rect_32bpp, upload_fourcc};

use super::buffer::{BufferId, BufferKind, PoolId};
use super::state::{CompositorState, SyncWakeMsg};
use super::surface::{
    IRect, PendingRelease, Persistent2dCb, QueuedCommit, SubsurfaceId, SurfaceContent, SurfaceId,
    SurfaceRole,
};
use super::syncobj::{SyncPoint, validate_commit_sync};

pub fn on_acquire_fence_ready(state: &mut CompositorState, sid: SurfaceId, seq: u64) {
    if let Some(surf) = state.surfaces.get_mut(&sid)
        && let Some(front) = surf.commit_queue.front_mut()
        && front.seq == seq
    {
        front.fence_ready = true;
    }
    drain_ready_commits(state, sid);
}

pub fn on_sync_point_materialized(state: &mut CompositorState, msg: SyncWakeMsg) {
    let acquire = {
        let Some(surf) = state.surfaces.get_mut(&msg.sid) else {
            return;
        };
        let Some(front) = surf.commit_queue.front_mut() else {
            return;
        };
        if front.seq != msg.seq {
            return;
        }
        front.pending_waiter = None;
        front.acquire_point.clone()
    };
    match msg.fence_fd {
        None => on_acquire_fence_ready(state, msg.sid, msg.seq),
        Some(fd) => {
            if is_sync_file_fd(fd.as_fd()) {
                if let Some(surf) = state.surfaces.get_mut(&msg.sid)
                    && let Some(front) = surf.commit_queue.front_mut()
                    && front.seq == msg.seq
                {
                    front.acquired_sync_fd = Some(fd);
                    front.fence_ready = true;
                }
                drain_ready_commits(state, msg.sid);
            } else {
                arm_acquire_fence(state, msg.sid, msg.seq, fd, acquire);
            }
        }
    }
}

pub fn enqueue_commit(state: &mut CompositorState, sid: SurfaceId) {
    if let Err((sync_obj, code, msg)) = validate_commit_sync(state, sid) {
        sync_obj.post_error(code, msg);
        return;
    }
    let seq = state.alloc_id();
    let Some(surf) = state.surfaces.get_mut(&sid) else {
        return;
    };
    let pending = std::mem::take(&mut surf.pending);
    // Preserve persistent buffer_scale and buffer_transform across commits.
    surf.pending.buffer_scale = pending.buffer_scale;
    surf.pending.buffer_transform = pending.buffer_transform;
    let has_acquire = pending.acquire_point.is_some();
    surf.commit_queue.push_back(QueuedCommit {
        seq,
        buffer: pending.buffer,
        buffer_scale: pending.buffer_scale,
        buffer_transform: pending.buffer_transform,
        damage_surface: pending.damage_surface,
        damage_buffer: pending.damage_buffer,
        opaque_region: pending.opaque_region,
        input_region: pending.input_region,
        frame_callbacks: pending.frame_callbacks,
        presentation_feedbacks: pending.presentation_feedbacks,
        acquire_point: pending.acquire_point,
        release_point: pending.release_point,
        viewport_src: pending.viewport_src,
        viewport_dst: pending.viewport_dst,
        dataspace: pending.dataspace,
        allow_tearing: pending.allow_tearing,
        fifo_set_barrier: pending.fifo_set_barrier,
        wait_fifo_barrier: pending.fifo_wait_barrier,
        pending_waiter: None,
        acquired_sync_fd: None,
        fence_armed: false,
        fence_ready: !has_acquire,
    });
    drain_ready_commits(state, sid);
}

/// Returns `true` if `sid` is a `wl_subsurface` that is synchronized or has any synchronized
/// ancestor subsurface (per the Wayland `wl_subsurface` specification).
pub fn is_effectively_synchronized(state: &CompositorState, mut sid: SurfaceId) -> bool {
    for _ in 0..16 {
        let Some(SurfaceRole::Subsurface(sub_id)) = state.surfaces.get(&sid).map(|s| s.role) else {
            return false;
        };
        let Some(sub) = state.subsurfaces.get(&sub_id) else {
            return false;
        };
        if sub.synchronized {
            return true;
        }
        sid = sub.parent_id;
    }
    false
}

/// Applies all cached synchronized commits on `sid` in FIFO order (and recursively its children).
pub fn flush_cached_commits(state: &mut CompositorState, sid: SurfaceId) {
    let cached: Vec<QueuedCommit> = state
        .surfaces
        .get_mut(&sid)
        .map(|s| s.cached_commits.drain(..).collect())
        .unwrap_or_default();
    for commit in cached {
        apply_commit(state, sid, commit);
    }
}

pub fn drain_ready_commits(state: &mut CompositorState, sid: SurfaceId) {
    loop {
        let next = {
            let sync_wake_tx = state.sync_wake_tx.clone();
            let visible = state.is_visible();
            let Some(surf) = state.surfaces.get_mut(&sid) else {
                return;
            };
            let Some(front) = surf.commit_queue.front_mut() else {
                return;
            };
            if front.wait_fifo_barrier && surf.fifo_barrier_pending && visible {
                return;
            }
            if !front.fence_ready {
                if !front.fence_armed {
                    front.fence_armed = true;
                    let commit_seq = front.seq;
                    if let Some(acq) = front.acquire_point.clone() {
                        match acq.timeline.take_or_subscribe_point(acq.point, move |fd| {
                            let _ = sync_wake_tx.send(SyncWakeMsg {
                                sid,
                                seq: commit_seq,
                                fence_fd: fd,
                            });
                        }) {
                            Ok(None) => {
                                front.fence_ready = true;
                            }
                            Ok(Some(fd)) => {
                                if is_sync_file_fd(fd.as_fd()) {
                                    front.acquired_sync_fd = Some(fd);
                                    front.fence_ready = true;
                                } else {
                                    arm_acquire_fence(state, sid, commit_seq, fd, Some(acq));
                                    return;
                                }
                            }
                            Err(waiter_id) => {
                                front.pending_waiter = Some((Arc::clone(&acq.timeline), waiter_id));
                                return;
                            }
                        }
                    } else {
                        front.fence_ready = true;
                    }
                } else {
                    return;
                }
            }
            surf.commit_queue.pop_front()
        };
        if let Some(commit) = next {
            if is_effectively_synchronized(state, sid) {
                if let Some(surf) = state.surfaces.get_mut(&sid) {
                    surf.cached_commits.push_back(commit);
                }
            } else {
                apply_commit(state, sid, commit);
            }
        }
    }
}

fn arm_acquire_fence(
    state: &mut CompositorState,
    sid: SurfaceId,
    commit_seq: u64,
    fd: OwnedFd,
    acquire: Option<SyncPoint>,
) {
    let source = Generic::new(fd, Interest::READ, Mode::OneShot);
    let res = state
        .loop_handle
        .insert_source(source, move |_readiness, _fd, comp_state| {
            // CRITICAL: NEVER `read()` the fence fd — guest `hostFence` shares this eventfd
            // and checks its counter in `isSignaled()`. Simply dropping the `OwnedFd` via
            // `PostAction::Remove` releases our dup cleanly.
            if let Some(acq) = &acquire {
                acq.timeline.mark_point_signaled(acq.point);
            }
            on_acquire_fence_ready(comp_state, sid, commit_seq);
            Ok(PostAction::Remove)
        });
    if let Err(err) = res {
        warn!(
            "failed to arm syncobj acquire fence on calloop (sid={}): {err}",
            sid.0
        );
        on_acquire_fence_ready(state, sid, commit_seq);
    }
}

fn apply_commit(state: &mut CompositorState, sid: SurfaceId, commit: QueuedCommit) {
    // Apply double-buffered subsurface placements and positions atomically on parent commit.
    let child_ids: Vec<SubsurfaceId> = state
        .surfaces
        .get(&sid)
        .map(|s| {
            s.subsurfaces_below
                .iter()
                .chain(s.subsurfaces_above.iter())
                .copied()
                .collect()
        })
        .unwrap_or_default();
    let mut child_surfaces = Vec::with_capacity(child_ids.len());
    for sub_id in child_ids {
        let placement = state.subsurfaces.get_mut(&sub_id).map(|sub| {
            sub.x = sub.pending_x;
            sub.y = sub.pending_y;
            child_surfaces.push(sub.surface_id);
            sub.pending_placement.take()
        });
        if let Some(Some((sibling, above))) = placement {
            super::surface_ext::apply_subsurface_placement(state, sub_id, sibling, above);
        }
    }

    if let Some(surf) = state.surfaces.get_mut(&sid) {
        surf.current.buffer_scale = commit.buffer_scale.max(1);
        surf.current.buffer_transform = commit.buffer_transform;
        if let Some(opaque) = commit.opaque_region {
            surf.current.opaque_rects = opaque;
        }
        if let Some(input) = commit.input_region {
            surf.current.input_rects = input;
        }
        if let Some(vsrc) = commit.viewport_src {
            surf.current.viewport_src = vsrc;
        }
        if let Some(vdst) = commit.viewport_dst {
            surf.current.viewport_dst = vdst;
        }
        if let Some(ds) = commit.dataspace {
            surf.current.dataspace = ds;
        }
        if let Some(tearing) = commit.allow_tearing {
            surf.current.allow_tearing = tearing;
        }
        if commit.fifo_set_barrier {
            surf.fifo_barrier_pending = true;
        }
    }

    state.pending_frame_callbacks.extend(commit.frame_callbacks);
    state
        .pending_presentation_feedbacks
        .extend(commit.presentation_feedbacks);

    if let Some(maybe_bid) = commit.buffer {
        match maybe_bid {
            None => apply_null_buffer(state, sid, commit.release_point),
            Some(bid) => apply_attached_buffer(
                state,
                sid,
                bid,
                &commit.damage_surface,
                &commit.damage_buffer,
                commit.acquired_sync_fd,
                commit.release_point,
            ),
        }
    } else if let Some(rp) = commit.release_point {
        rp.signal_immediate();
    }

    // Recursively flush cached commits for synchronized child subsurfaces.
    for child_sid in child_surfaces {
        flush_cached_commits(state, child_sid);
    }

    super::shell::on_surface_committed(state, sid);
    super::gestures::refresh_idle_inhibit(state);
    state.mark_scene_dirty();
}

fn apply_null_buffer(
    state: &mut CompositorState,
    sid: SurfaceId,
    release_point: Option<SyncPoint>,
) {
    if let Some(rp) = release_point {
        rp.signal_immediate();
    }
    let old_release = state.surfaces.get_mut(&sid).and_then(|s| {
        s.current.content = SurfaceContent::None;
        s.current.held_3d_release.take()
    });
    if let Some(rel) = old_release {
        state.release_or_defer_3d_buffer(rel);
    }
    super::shell::on_surface_unmapped(state, sid);
}

fn apply_attached_buffer(
    state: &mut CompositorState,
    sid: SurfaceId,
    bid: BufferId,
    damage_surface: &[IRect],
    damage_buffer: &[IRect],
    acquire_fence: Option<OwnedFd>,
    release_point: Option<SyncPoint>,
) {
    let Some((wl_buf, kind)) = state
        .buffers
        .buffers
        .get(&bid)
        .map(|b| (b.resource.clone(), b.kind.clone()))
    else {
        if let Some(rp) = release_point {
            rp.signal_immediate();
        }
        return;
    };

    match kind {
        BufferKind::Shm {
            pool_id,
            offset,
            width,
            height,
            stride,
            drm_fourcc,
        } => {
            apply_shm_buffer(
                state,
                sid,
                pool_id,
                offset,
                width,
                height,
                stride,
                drm_fourcc,
                damage_surface,
                damage_buffer,
            );
            // 2D upload completed synchronously into gfxstream; release client wl_buffer immediately.
            PendingRelease {
                cb_handle: 0,
                buffer: wl_buf,
                release_point,
            }
            .send();
        }
        BufferKind::Dmabuf {
            cb_handle,
            width,
            height,
            drm_fourcc,
            y_invert,
        } => {
            let replaced = state.surfaces.get_mut(&sid).and_then(|s| {
                s.current.content = SurfaceContent::Texture {
                    cb_handle,
                    buf_width: width,
                    buf_height: height,
                    drm_fourcc,
                    y_invert,
                    acquire_fence,
                };
                s.current.held_3d_release.replace(PendingRelease {
                    cb_handle,
                    buffer: wl_buf,
                    release_point,
                })
            });
            if let Some(prev) = replaced {
                state.release_or_defer_3d_buffer(prev);
            }
        }
        BufferKind::SinglePixel { r, g, b, a } => {
            let replaced = state.surfaces.get_mut(&sid).and_then(|s| {
                s.current.content = SurfaceContent::SolidColor { r, g, b, a };
                s.current.held_3d_release.take()
            });
            if let Some(prev) = replaced {
                state.release_or_defer_3d_buffer(prev);
            }
            PendingRelease {
                cb_handle: 0,
                buffer: wl_buf,
                release_point,
            }
            .send();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_shm_buffer(
    state: &mut CompositorState,
    sid: SurfaceId,
    pool_id: PoolId,
    offset: usize,
    width: i32,
    height: i32,
    stride: usize,
    drm_fourcc: u32,
    damage_surface: &[IRect],
    damage_buffer: &[IRect],
) {
    let Some((upload_fmt, swizzle_rb)) = upload_fourcc(drm_fourcc, false) else {
        return;
    };
    let (scale, existing_cb) = match state.surfaces.get(&sid) {
        Some(s) => (s.current.buffer_scale.max(1), s.current.cb_2d),
        None => return,
    };

    let (cb_handle, force_full) = match existing_cb {
        Some(cb) if cb.width == width && cb.height == height && cb.upload_fourcc == upload_fmt => {
            (cb.cb_handle, false)
        }
        old => {
            let Some(new_cb) = state.backend.create_2d_buffer(width, height, upload_fmt) else {
                warn!("create_2d_buffer({width}x{height}) failed for wl_shm");
                return;
            };
            if let Some(prev) = old {
                state.defer_close_cb(prev.cb_handle);
            }
            if let Some(s) = state.surfaces.get_mut(&sid) {
                s.current.cb_2d = Some(Persistent2dCb {
                    cb_handle: new_cb,
                    width,
                    height,
                    upload_fourcc: upload_fmt,
                });
            }
            (new_cb, true)
        }
    };

    let rect = if force_full {
        PixelRect {
            x: 0,
            y: 0,
            width: width as usize,
            height: height as usize,
        }
    } else {
        match compute_clamped_damage(width, height, scale, damage_surface, damage_buffer) {
            Some(r) => r,
            None => PixelRect {
                x: 0,
                y: 0,
                width: width as usize,
                height: height as usize,
            },
        }
    };

    let read_res = {
        let Some(pool) = state.buffers.pools.get(&pool_id) else {
            return;
        };
        let force_opaque = is_opaque_fourcc(drm_fourcc);
        match pool.read_rect_rows(offset, stride, rect, &mut state.buffers.read_scratch) {
            Ok((rows, local_rect)) => pack_rect_32bpp(
                rows,
                stride,
                local_rect,
                swizzle_rb,
                force_opaque,
                &mut state.buffers.pack_scratch,
            ),
            Err(e) => Err(e),
        }
    };

    match read_res {
        Ok(()) => {
            if let Err(err) = state.backend.update_2d_buffer(
                cb_handle,
                rect.x as i32,
                rect.y as i32,
                rect.width as i32,
                rect.height as i32,
                upload_fmt,
                &state.buffers.pack_scratch,
            ) {
                warn!("update_2d_buffer(cb={cb_handle}) failed: {err}");
            }
        }
        Err(reason) => {
            warn!("wl_shm safe read failed (sid={}): {reason}", sid.0);
            if let Some(s) = state.surfaces.get(&sid) {
                s.resource
                    .post_error(wl_shm::Error::InvalidFd, reason.to_string());
            }
            return;
        }
    }

    let replaced = state.surfaces.get_mut(&sid).and_then(|s| {
        s.current.content = SurfaceContent::Texture {
            cb_handle,
            buf_width: width,
            buf_height: height,
            drm_fourcc,
            y_invert: false,
            acquire_fence: None,
        };
        s.current.held_3d_release.take()
    });
    if let Some(prev) = replaced {
        state.pending_frame_releases.push(prev);
    }
}

fn compute_clamped_damage(
    buf_w: i32,
    buf_h: i32,
    scale: i32,
    damage_surface: &[IRect],
    damage_buffer: &[IRect],
) -> Option<PixelRect> {
    if damage_surface.is_empty() && damage_buffer.is_empty() {
        return None;
    }
    let mut min_x = buf_w;
    let mut min_y = buf_h;
    let mut max_x = 0i32;
    let mut max_y = 0i32;

    let mut include = |x0: i32, y0: i32, x1: i32, y1: i32| {
        let cx0 = x0.clamp(0, buf_w);
        let cy0 = y0.clamp(0, buf_h);
        let cx1 = x1.clamp(0, buf_w);
        let cy1 = y1.clamp(0, buf_h);
        if cx1 > cx0 && cy1 > cy0 {
            min_x = min_x.min(cx0);
            min_y = min_y.min(cy0);
            max_x = max_x.max(cx1);
            max_y = max_y.max(cy1);
        }
    };

    for r in damage_buffer {
        if r.width > 0 && r.height > 0 {
            include(
                r.x,
                r.y,
                r.x.saturating_add(r.width),
                r.y.saturating_add(r.height),
            );
        }
    }
    for r in damage_surface {
        if r.width > 0 && r.height > 0 {
            let x0 = r.x.saturating_mul(scale);
            let y0 = r.y.saturating_mul(scale);
            let x1 = r.x.saturating_add(r.width).saturating_mul(scale);
            let y1 = r.y.saturating_add(r.height).saturating_mul(scale);
            include(x0, y0, x1, y1);
        }
    }

    if max_x > min_x && max_y > min_y {
        Some(PixelRect {
            x: min_x as usize,
            y: min_y as usize,
            width: (max_x - min_x) as usize,
            height: (max_y - min_y) as usize,
        })
    } else {
        None
    }
}

/// Returns `true` iff `fd` is a real Linux kernel `sync_file` FD (verified via
/// `SYNC_IOC_FILE_INFO`), which can be passed straight to `ASurfaceTransaction_setBuffer` or
/// `eglCreateSyncKHR(EGL_SYNC_NATIVE_FENCE_ANDROID)` without waiting on the CPU.
fn is_sync_file_fd(fd: BorrowedFd<'_>) -> bool {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::fd::AsRawFd;
        // _IOWR('>', 4, struct sync_file_info) — struct sync_file_info is 56 bytes on 64-bit Linux.
        const SYNC_IOC_FILE_INFO: libc::Ioctl = 0xC038_3E04u32 as libc::Ioctl;
        #[repr(C)]
        struct SyncFileInfo {
            name: [u8; 32],
            status: i32,
            flags: u32,
            num_fences: u32,
            pad: u32,
            sync_fence_info: u64,
        }
        let mut info = SyncFileInfo {
            name: [0; 32],
            status: 0,
            flags: 0,
            num_fences: 0,
            pad: 0,
            sync_fence_info: 0,
        };
        // SAFETY: `fd` is a valid open descriptor and `info` matches Linux `struct sync_file_info`.
        unsafe { libc::ioctl(fd.as_raw_fd(), SYNC_IOC_FILE_INFO, &mut info) == 0 }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = fd;
        false
    }
}
