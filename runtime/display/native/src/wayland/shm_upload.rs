//! Double-buffered 2D `wl_shm` surface staging and direct-to-AHB damage uploads.

use log::warn;
use wayland_server::{Resource, protocol::wl_shm};

use crate::bridge::ShmUploadError;
use crate::pixel::{PixelRect, is_supported_fourcc};

use super::buffer::PoolId;
use super::state::CompositorState;
use super::surface::{IRect, Persistent2dCb, SurfaceContent, SurfaceId};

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
        Some(cb) if cb.width == width && cb.height == height && cb.drm_fourcc == drm_fourcc => {
            let front = cb.front_idx;
            let back = 1 - front;
            if !state.is_cb_busy_on_display(cb.slots[front]) {
                // Front slot has not been presented yet (coalesced commits before VSYNC):
                // update it in place without touching a back slot that HWC may still scan out.
                let next = Persistent2dCb {
                    back_pending_damage: cb.back_pending_damage.map(|prev| prev.union(cur_damage)),
                    ..cb
                };
                (cb.slots[front], cur_damage, next)
            } else {
                // Front slot is displayed or in flight: ping-pong to the back slot and catch it
                // up with the union of missed front-slot damage plus the new commit damage.
                let upload_rect = cb
                    .back_pending_damage
                    .map_or(full_rect, |prev| prev.union(cur_damage));
                let next = Persistent2dCb {
                    front_idx: back,
                    back_pending_damage: Some(cur_damage),
                    ..cb
                };
                (cb.slots[back], upload_rect, next)
            }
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
                    state.defer_close_cb(h);
                }
            }
            let created = Persistent2dCb {
                slots: [slot0, slot1],
                front_idx: 0,
                width,
                height,
                drm_fourcc,
                back_pending_damage: None,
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
        state.pending_frame_releases.push(prev);
    }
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
