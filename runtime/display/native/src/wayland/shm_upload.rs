//! Double-buffered 2D `wl_shm` surface staging and direct-to-AHB damage uploads.

use log::warn;
use wayland_server::{Resource, protocol::wl_shm};

use crate::bridge::ShmUploadError;
use crate::pixel::{PixelRect, is_supported_fourcc};

use super::buffer::PoolId;
use super::state::CompositorState;
use super::surface::{IRect, MAX_2D_SLOTS, Persistent2dCb, SlotSync, SurfaceContent, SurfaceId};

#[allow(clippy::too_many_arguments)]
pub fn apply_shm_buffer(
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
    if !is_supported_fourcc(drm_fourcc) || width <= 0 || height <= 0 {
        return;
    }
    let (scale, existing_cb) = match state.surfaces.get(&sid) {
        Some(s) => (s.current.buffer_scale.max(1), s.current.cb_2d),
        None => return,
    };

    let full_rect = PixelRect {
        x: 0,
        y: 0,
        width: width as usize,
        height: height as usize,
    };
    let cur_damage = compute_clamped_damage(width, height, scale, damage_surface, damage_buffer)
        .unwrap_or(full_rect);

    let reused_size = existing_cb
        .is_some_and(|cb| cb.width == width && cb.height == height && cb.drm_fourcc == drm_fourcc);
    let (target_cb, upload_rect, next_cb) = match existing_cb {
        Some(mut cb) if cb.width == width && cb.height == height && cb.drm_fourcc == drm_fourcc => {
            let target_idx = select_2d_slot(state, &mut cb);
            let upload_rect = match cb.slot_sync[target_idx] {
                SlotSync::Uninitialized => full_rect,
                SlotSync::Current => cur_damage,
                SlotSync::Behind(prev) => prev.union(cur_damage),
            };
            for idx in 0..MAX_2D_SLOTS {
                if idx == target_idx || cb.slots[idx] == 0 {
                    continue;
                }
                cb.slot_sync[idx] = match cb.slot_sync[idx] {
                    SlotSync::Uninitialized => SlotSync::Uninitialized,
                    SlotSync::Current => SlotSync::Behind(cur_damage),
                    SlotSync::Behind(prev) => SlotSync::Behind(prev.union(cur_damage)),
                };
            }
            cb.slot_sync[target_idx] = SlotSync::Current;
            cb.front_idx = target_idx;
            (cb.slots[target_idx], upload_rect, cb)
        }
        old => {
            let Some(slot0) = state.backend.create_2d_buffer(width, height, drm_fourcc) else {
                warn!("create_2d_buffer({width}x{height}) slot0 failed for wl_shm");
                return;
            };
            let Some(slot1) = state.backend.create_2d_buffer(width, height, drm_fourcc) else {
                state.backend.close_color_buffer(slot0);
                warn!("create_2d_buffer({width}x{height}) slot1 failed for wl_shm");
                return;
            };
            if let Some(prev) = old {
                for h in prev.slots {
                    if h != 0 {
                        state.defer_close_cb(h);
                    }
                }
            }
            let created = Persistent2dCb {
                slots: [slot0, slot1, 0],
                slot_sync: [
                    SlotSync::Current,
                    SlotSync::Uninitialized,
                    SlotSync::Uninitialized,
                ],
                front_idx: 0,
                width,
                height,
                drm_fourcc,
            };
            if let Some(s) = state.surfaces.get_mut(&sid) {
                s.current.cb_2d = Some(created);
            }
            (slot0, full_rect, created)
        }
    };

    let upload_res = {
        let Some(pool) = state.buffers.pools.get(&pool_id) else {
            return;
        };
        match pool.as_shm_source(offset, stride, upload_rect) {
            Ok(src) => state.backend.upload_2d_buffer(target_cb, upload_rect, src),
            Err(reason) => Err(ShmUploadError::InvalidSource(reason)),
        }
    };

    match upload_res {
        Ok(()) => {}
        Err(ShmUploadError::InvalidSource(reason)) => {
            warn!("wl_shm safe read failed (sid={}): {reason}", sid.0);
            if let Some(s) = state.surfaces.get(&sid) {
                s.resource
                    .post_error(wl_shm::Error::InvalidFd, reason.to_string());
            }
            return;
        }
        Err(ShmUploadError::Backend(err)) => {
            warn!("upload_2d_buffer(cb={target_cb}) failed: {err}");
        }
    }

    let replaced = state.surfaces.get_mut(&sid).and_then(|s| {
        s.current.cb_2d = Some(next_cb);
        if reused_size && !s.current.needs_full_present_damage {
            s.current.pending_present_damage = Some(
                s.current
                    .pending_present_damage
                    .map_or(cur_damage, |prev| prev.union(cur_damage)),
            );
        } else {
            s.current.needs_full_present_damage = true;
            s.current.pending_present_damage = None;
        }
        s.current.content = SurfaceContent::Texture {
            cb_handle: target_cb,
            buf_width: width,
            buf_height: height,
            drm_fourcc,
            y_invert: false,
            acquire_fence: None,
        };
        s.current.held_3d_release.take()
    });
    if let Some(prev) = replaced {
        state.release_or_defer_3d_buffer(prev);
    }
}

/// Chooses the staging AHB slot for the next 2D `wl_shm` commit:
/// 1. If the current front slot is not displayed or in flight, update it in place (coalesced commits).
/// 2. Otherwise pick an allocated non-busy slot (preferring already-initialized slots to keep partial damage small).
/// 3. If all allocated slots are busy (e.g. one displayed by HWC + one in-flight Tier 1 transaction),
///    lazily allocate the 3rd slot so CPU writes never race against live scanout.
/// 4. If all 3 slots are simultaneously busy, fall back to a non-displayed slot if any, else the next slot.
fn select_2d_slot(state: &CompositorState, cb: &mut Persistent2dCb) -> usize {
    let front = cb.front_idx;
    if cb.slots[front] != 0 && !state.is_cb_busy_on_display(cb.slots[front]) {
        return front;
    }

    let mut best_free: Option<usize> = None;
    for offset in 1..MAX_2D_SLOTS {
        let idx = (front + offset) % MAX_2D_SLOTS;
        let handle = cb.slots[idx];
        if handle == 0 || state.is_cb_busy_on_display(handle) {
            continue;
        }
        if !matches!(cb.slot_sync[idx], SlotSync::Uninitialized) {
            return idx;
        }
        if best_free.is_none() {
            best_free = Some(idx);
        }
    }
    if let Some(idx) = best_free {
        return idx;
    }

    for idx in 0..MAX_2D_SLOTS {
        if cb.slots[idx] == 0 {
            if let Some(handle) = state
                .backend
                .create_2d_buffer(cb.width, cb.height, cb.drm_fourcc)
            {
                cb.slots[idx] = handle;
                cb.slot_sync[idx] = SlotSync::Uninitialized;
                return idx;
            }
            break;
        }
    }

    for offset in 0..MAX_2D_SLOTS {
        let idx = (front + offset) % MAX_2D_SLOTS;
        if cb.slots[idx] != 0 && !state.is_cb_presented_or_submitted(cb.slots[idx]) {
            return idx;
        }
    }
    for offset in 1..MAX_2D_SLOTS {
        let idx = (front + offset) % MAX_2D_SLOTS;
        if cb.slots[idx] != 0 && !state.is_cb_displayed(cb.slots[idx]) {
            return idx;
        }
    }
    (front + 1) % MAX_2D_SLOTS
}

pub(super) fn compute_clamped_damage(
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
