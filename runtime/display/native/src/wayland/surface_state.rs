//! Per-surface rendering, 2D `wl_shm` 3-slot staging, and 3D deferred release state attached
//! to Smithay's `SurfaceData::data_map`.

use std::os::fd::OwnedFd;
use std::sync::Mutex;

use smithay::utils::{Logical, Rectangle, Size};
use smithay::wayland::compositor::{
    RectangleKind, RegionAttributes, SurfaceAttributes, SurfaceData, with_states,
};
use smithay::wayland::viewporter::ViewportCachedState;
use wayland_server::Resource;
use wayland_server::protocol::{wl_buffer::WlBuffer, wl_output::Transform, wl_surface::WlSurface};

use crate::pixel::PixelRect;

use super::state::CompositorState;
use super::syncobj::SyncPoint;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

pub const MAX_2D_SLOTS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotSync {
    /// Slot has never been uploaded (or was just lazily allocated) and requires a full upload.
    Uninitialized,
    /// Slot contains the exact pixels of the latest commit.
    Current,
    /// Slot lags behind the latest commit by the union of damage rects since its last upload.
    Behind(PixelRect),
}

/// Staging `AHardwareBuffer` pool (2 eager slots + 1 lazy slot on contention) for a 2D `wl_shm`
/// surface. Uploading into a non-busy slot prevents tearing and `AHardwareBuffer_lock` contention
/// with SurfaceFlinger/HWC scanout and async in-flight Tier 1 transactions, while `slot_sync`
/// keeps partial-damage uploads lossless across slot switches.
#[derive(Clone, Copy, Debug)]
pub struct Persistent2dCb {
    pub slots: [u32; MAX_2D_SLOTS],
    pub slot_sync: [SlotSync; MAX_2D_SLOTS],
    pub front_idx: usize,
    pub width: i32,
    pub height: i32,
    pub drm_fourcc: u32,
}

#[derive(Debug)]
pub enum SurfaceContent {
    None,
    Texture {
        cb_handle: u32,
        buf_width: i32,
        buf_height: i32,
        drm_fourcc: u32,
        y_invert: bool,
        acquire_fence: Option<OwnedFd>,
    },
    SolidColor {
        r: u8,
        g: u8,
        b: u8,
        a: u8,
    },
}

pub struct PendingRelease {
    pub cb_handle: u32,
    pub buffer: WlBuffer,
    pub release_point: Option<SyncPoint>,
}

impl PendingRelease {
    pub fn send(self) {
        self.send_with_fence(None);
    }

    pub fn send_with_fence(self, fence: Option<OwnedFd>) {
        if let Some(rp) = self.release_point {
            rp.signal_with_fence(fence);
        }
        if self.buffer.is_alive() {
            self.buffer.release();
        }
    }
}

pub struct SurfaceRenderState {
    pub content: SurfaceContent,
    pub cb_2d: Option<Persistent2dCb>,
    pub held_3d_release: Option<PendingRelease>,
    pub pending_present_damage: Option<PixelRect>,
    pub needs_full_present_damage: bool,
    pub last_buffer_scale: i32,
    pub last_buffer_transform: Transform,
    pub last_viewport_src: Option<Rectangle<f64, Logical>>,
    pub last_viewport_dst: Option<Size<i32, Logical>>,
}

impl Default for SurfaceRenderState {
    fn default() -> Self {
        Self {
            content: SurfaceContent::None,
            cb_2d: None,
            held_3d_release: None,
            pending_present_damage: None,
            needs_full_present_damage: true,
            last_buffer_scale: 1,
            last_buffer_transform: Transform::Normal,
            last_viewport_src: None,
            last_viewport_dst: None,
        }
    }
}

pub fn with_render_state<R>(
    surface: &WlSurface,
    f: impl FnOnce(&mut SurfaceRenderState) -> R,
) -> R {
    with_states(surface, |states| with_render_state_from_data(states, f))
}

pub fn with_render_state_from_data<R>(
    states: &SurfaceData,
    f: impl FnOnce(&mut SurfaceRenderState) -> R,
) -> R {
    let lock = states
        .data_map
        .get_or_insert_threadsafe(|| Mutex::new(SurfaceRenderState::default()));
    let mut guard = lock.lock().unwrap();
    f(&mut guard)
}

pub fn buffer_logical_size(
    buf_w: i32,
    buf_h: i32,
    buffer_scale: i32,
    buffer_transform: Transform,
) -> Size<i32, Logical> {
    let scale = buffer_scale.max(1);
    let (w, h) = match buffer_transform {
        Transform::_90 | Transform::_270 | Transform::Flipped90 | Transform::Flipped270 => {
            (buf_h, buf_w)
        }
        _ => (buf_w, buf_h),
    };
    Size::from(((w / scale).max(1), (h / scale).max(1)))
}

pub fn surface_logical_size(surface: &WlSurface) -> Option<(i32, i32)> {
    with_states(surface, surface_logical_size_from_data)
}

pub fn surface_logical_size_from_data(states: &SurfaceData) -> Option<(i32, i32)> {
    let content_dims = with_render_state_from_data(states, |r| match r.content {
        SurfaceContent::None => None,
        SurfaceContent::SolidColor { .. } => Some(None),
        SurfaceContent::Texture {
            buf_width,
            buf_height,
            ..
        } => Some(Some((buf_width, buf_height))),
    })?;
    let vp = *states.cached_state.get::<ViewportCachedState>().current();
    if let Some(dst) = vp.dst {
        return Some((dst.w.max(1), dst.h.max(1)));
    }
    if let Some(src) = vp.src {
        return Some((
            src.size.w.round().max(1.0) as i32,
            src.size.h.round().max(1.0) as i32,
        ));
    }
    match content_dims {
        None => Some((1, 1)),
        Some((buf_w, buf_h)) => {
            let mut attrs = states.cached_state.get::<SurfaceAttributes>();
            let cur = attrs.current();
            let sz = buffer_logical_size(buf_w, buf_h, cur.buffer_scale, cur.buffer_transform);
            Some((sz.w, sz.h))
        }
    }
}

pub fn surface_is_mapped(surface: &WlSurface) -> bool {
    if !surface.is_alive() {
        return false;
    }
    with_render_state(surface, |r| !matches!(r.content, SurfaceContent::None))
}

pub fn surface_opaque_covers_all(states: &SurfaceData, w: i32, h: i32) -> bool {
    if w <= 0 || h <= 0 {
        return false;
    }
    let mut attrs = states.cached_state.get::<SurfaceAttributes>();
    let Some(region) = attrs.current().opaque_region.as_ref() else {
        return false;
    };
    region_covers_rect(region, w, h)
}

fn region_covers_rect(region: &RegionAttributes, w: i32, h: i32) -> bool {
    let mut covered = false;
    for (kind, rect) in &region.rects {
        match kind {
            RectangleKind::Add => {
                if rect.loc.x <= 0
                    && rect.loc.y <= 0
                    && rect.loc.x.saturating_add(rect.size.w) >= w
                    && rect.loc.y.saturating_add(rect.size.h) >= h
                {
                    covered = true;
                }
            }
            RectangleKind::Subtract => {
                let rx0 = rect.loc.x;
                let ry0 = rect.loc.y;
                let rx1 = rx0.saturating_add(rect.size.w);
                let ry1 = ry0.saturating_add(rect.size.h);
                if rx1 > 0 && ry1 > 0 && rx0 < w && ry0 < h {
                    covered = false;
                }
            }
        }
    }
    covered
}

pub fn surface_contains_input_point(states: &SurfaceData, local_x: f64, local_y: f64) -> bool {
    let Some((w, h)) = surface_logical_size_from_data(states) else {
        return false;
    };
    if local_x < 0.0 || local_y < 0.0 || local_x >= f64::from(w) || local_y >= f64::from(h) {
        return false;
    }
    let mut attrs = states.cached_state.get::<SurfaceAttributes>();
    match attrs.current().input_region.as_ref() {
        None => true,
        Some(region) => region.contains((local_x.floor() as i32, local_y.floor() as i32)),
    }
}

pub fn surface_has_2d_cb(surface: &WlSurface, cb: u32) -> bool {
    with_states(surface, |states| {
        states
            .data_map
            .get::<Mutex<SurfaceRenderState>>()
            .is_some_and(|lock| {
                lock.lock()
                    .unwrap()
                    .cb_2d
                    .is_some_and(|c| c.slots.contains(&cb))
            })
    })
}

pub fn cleanup_surface_render_state(state: &mut CompositorState, surface: &WlSurface) {
    let (cb_2d, held) = with_render_state(surface, |r| {
        r.content = SurfaceContent::None;
        (r.cb_2d.take(), r.held_3d_release.take())
    });
    if let Some(pool) = cb_2d {
        for handle in pool.slots {
            if handle != 0 {
                state.defer_close_cb(handle);
            }
        }
    }
    if let Some(rel) = held {
        state.release_or_defer_3d_buffer(rel);
    }
}
