//! Lazy 3-slot 2D `wl_shm` surface staging and direct-to-AHB damage uploads.

use log::warn;
use smithay::wayland::compositor::Damage;
use wayland_server::{
    Resource,
    protocol::{wl_output::Transform as WlTransform, wl_shm, wl_surface::WlSurface},
};

use crate::bridge::ShmUploadError;
use crate::pixel::{PixelRect, is_supported_fourcc};

use super::shm::ShmBufferData;
use super::state::CompositorState;
use super::surface_state::{
    MAX_2D_SLOTS, Persistent2dCb, SlotSync, SurfaceContent, with_render_state,
};

#[allow(clippy::too_many_arguments)]
pub fn apply_shm_buffer(
    state: &mut CompositorState,
    surface: &WlSurface,
    buf: &ShmBufferData,
    buffer_scale: i32,
    buffer_transform: WlTransform,
    has_viewport: bool,
    damage: &[Damage],
) {
    if !is_supported_fourcc(buf.drm_fourcc) || buf.width <= 0 || buf.height <= 0 {
        return;
    }
    let Some(pool_arc) = buf.pool.as_ref() else {
        return;
    };
    let scale = buffer_scale.max(1);
    let existing_cb = with_render_state(surface, |r| r.cb_2d);
    let full_rect = PixelRect {
        x: 0,
        y: 0,
        width: buf.width as usize,
        height: buf.height as usize,
    };
    let cur_damage = compute_clamped_damage(
        buf.width,
        buf.height,
        scale,
        buffer_transform,
        has_viewport,
        damage,
    )
    .unwrap_or(full_rect);

    let reused_size = existing_cb.is_some_and(|cb| {
        cb.width == buf.width && cb.height == buf.height && cb.drm_fourcc == buf.drm_fourcc
    });
    let Some((target_cb, upload_rect, next_cb)) =
        prepare_2d_slot(state, surface, existing_cb, buf, full_rect, cur_damage)
    else {
        return;
    };

    let upload_res = {
        let guard = pool_arc.lock().unwrap();
        let Some(pool) = guard.as_ref() else {
            return;
        };
        match pool.as_shm_source(buf.offset, buf.stride, upload_rect) {
            Ok(src) => state.backend.upload_2d_buffer(target_cb, upload_rect, src),
            Err(reason) => Err(ShmUploadError::InvalidSource(reason)),
        }
    };

    match upload_res {
        Ok(()) => {}
        Err(ShmUploadError::InvalidSource(reason)) => {
            warn!(
                "wl_shm safe read failed (surface={}): {reason}",
                surface.id()
            );
            surface.post_error(wl_shm::Error::InvalidFd, reason.to_string());
            return;
        }
        Err(ShmUploadError::Backend(err)) => {
            warn!("upload_2d_buffer(cb={target_cb}) failed: {err}");
            return;
        }
    }

    commit_shm_render_state(
        state,
        surface,
        buf,
        target_cb,
        next_cb,
        reused_size,
        cur_damage,
    );
}

fn commit_shm_render_state(
    state: &mut CompositorState,
    surface: &WlSurface,
    buf: &ShmBufferData,
    target_cb: u32,
    next_cb: Persistent2dCb,
    reused_size: bool,
    cur_damage: PixelRect,
) {
    let replaced = with_render_state(surface, |r| {
        r.cb_2d = Some(next_cb);
        if reused_size && !r.needs_full_present_damage {
            r.pending_present_damage = Some(
                r.pending_present_damage
                    .map_or(cur_damage, |prev| prev.union(cur_damage)),
            );
        } else {
            r.needs_full_present_damage = true;
            r.pending_present_damage = None;
        }
        r.content = SurfaceContent::Texture {
            cb_handle: target_cb,
            buf_width: buf.width,
            buf_height: buf.height,
            drm_fourcc: buf.drm_fourcc,
            y_invert: false,
            acquire_fence: None,
        };
        r.held_3d_release.take()
    });
    if let Some(prev) = replaced {
        state.release_or_defer_3d_buffer(prev);
    }
}

fn prepare_2d_slot(
    state: &mut CompositorState,
    surface: &WlSurface,
    existing_cb: Option<Persistent2dCb>,
    buf: &ShmBufferData,
    full_rect: PixelRect,
    cur_damage: PixelRect,
) -> Option<(u32, PixelRect, Persistent2dCb)> {
    match existing_cb {
        Some(mut cb)
            if cb.width == buf.width
                && cb.height == buf.height
                && cb.drm_fourcc == buf.drm_fourcc =>
        {
            let prev_slots = cb.slots;
            let target_idx = select_2d_slot(state, &mut cb);
            if cb.slots != prev_slots {
                // Persist any lazily-allocated 3rd AHB slot before upload so early returns on
                // invalid shm sources never leak the handle; keep `slot_sync` Uninitialized and
                // `front_idx` unchanged until upload succeeds.
                with_render_state(surface, |r| {
                    if let Some(cur) = r.cb_2d.as_mut() {
                        for idx in 0..MAX_2D_SLOTS {
                            if cur.slots[idx] == 0 && cb.slots[idx] != 0 {
                                cur.slots[idx] = cb.slots[idx];
                                cur.slot_sync[idx] = SlotSync::Uninitialized;
                            }
                        }
                    }
                });
            }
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
            Some((cb.slots[target_idx], upload_rect, cb))
        }
        old => allocate_initial_2d_slots(state, surface, old, buf, full_rect),
    }
}

fn allocate_initial_2d_slots(
    state: &mut CompositorState,
    surface: &WlSurface,
    old: Option<Persistent2dCb>,
    buf: &ShmBufferData,
    full_rect: PixelRect,
) -> Option<(u32, PixelRect, Persistent2dCb)> {
    let Some(slot0) = state
        .backend
        .create_2d_buffer(buf.width, buf.height, buf.drm_fourcc)
    else {
        warn!(
            "create_2d_buffer({}x{}) slot0 failed for wl_shm",
            buf.width, buf.height
        );
        return None;
    };
    let Some(slot1) = state
        .backend
        .create_2d_buffer(buf.width, buf.height, buf.drm_fourcc)
    else {
        state.backend.close_color_buffer(slot0);
        warn!(
            "create_2d_buffer({}x{}) slot1 failed for wl_shm",
            buf.width, buf.height
        );
        return None;
    };
    if let Some(prev) = old {
        for h in prev.slots {
            if h != 0 {
                state.defer_close_cb(h);
            }
        }
    }
    let uninitialized = Persistent2dCb {
        slots: [slot0, slot1, 0],
        slot_sync: [
            SlotSync::Uninitialized,
            SlotSync::Uninitialized,
            SlotSync::Uninitialized,
        ],
        front_idx: 0,
        width: buf.width,
        height: buf.height,
        drm_fourcc: buf.drm_fourcc,
    };
    with_render_state(surface, |r| {
        r.cb_2d = Some(uninitialized);
    });
    let mut created = uninitialized;
    created.slot_sync[0] = SlotSync::Current;
    Some((slot0, full_rect, created))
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
    buffer_transform: WlTransform,
    has_viewport: bool,
    damage: &[Damage],
) -> Option<PixelRect> {
    if damage.is_empty() {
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

    for entry in damage {
        match entry {
            Damage::Buffer(r) if r.size.w > 0 && r.size.h > 0 => {
                include(
                    r.loc.x,
                    r.loc.y,
                    r.loc.x.saturating_add(r.size.w),
                    r.loc.y.saturating_add(r.size.h),
                );
            }
            Damage::Surface(r) if r.size.w > 0 && r.size.h > 0 => {
                // Surface-space damage cannot be scaled linearly into buffer pixels when
                // a viewport crop/scale or non-identity buffer transform is active; fall back
                // to full-buffer damage so no updated pixels are clipped.
                if has_viewport || buffer_transform != WlTransform::Normal {
                    return None;
                }
                let x0 = r.loc.x.saturating_mul(scale);
                let y0 = r.loc.y.saturating_mul(scale);
                let x1 = r.loc.x.saturating_add(r.size.w).saturating_mul(scale);
                let y1 = r.loc.y.saturating_add(r.size.h).saturating_mul(scale);
                include(x0, y0, x1, y1);
            }
            _ => {}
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
