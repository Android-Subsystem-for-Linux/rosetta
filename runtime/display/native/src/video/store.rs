//! Shared handle store mapping `0xC000_0000..=0xFFFF_FFFF` handles to zero-copy hardware-decoded
//! `OwnedVideoImage` frames so V4L2, `GpuRegistry`, `WaylandServer`, `SurfaceControlPresenter`,
//! and `NativeEglPresenter` share a single refcounted lifetime.

use std::collections::HashMap;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::sync::{Arc, Mutex};

use ndk::hardware_buffer_format::HardwareBufferFormat;

use crate::bridge;
use crate::gpu_registry::GpuRegistry;
use crate::pixel::{DRM_FORMAT_NV12, DRM_FORMAT_P010};
use crate::presenter::ahb_2d::{ARect, OwnedAhb};

use super::image_reader::OwnedVideoImage;

/// Disjoint handle space above `NATIVE_2D_ID_BASE` (`0x8000_0000..0xBFFF_FFFF`).
pub const VIDEO_FRAME_ID_BASE: u32 = 0xC000_0000;

pub fn is_video_frame_handle(cb_handle: u32) -> bool {
    cb_handle >= VIDEO_FRAME_ID_BASE
}

struct VideoFrameEntry {
    image: Arc<OwnedVideoImage>,
    refs: usize,
    imported_to_gl: bool,
}

struct StoreInner {
    next_id: u32,
    entries: HashMap<u32, VideoFrameEntry>,
}

pub struct VideoFrameStore {
    gpu_registry: Arc<GpuRegistry>,
    inner: Mutex<StoreInner>,
}

impl VideoFrameStore {
    pub fn new(gpu_registry: Arc<GpuRegistry>) -> Self {
        Self {
            gpu_registry,
            inner: Mutex::new(StoreInner {
                next_id: VIDEO_FRAME_ID_BASE,
                entries: HashMap::new(),
            }),
        }
    }

    /// Registers a freshly acquired video frame alongside its host `memfd` token in `GpuRegistry`.
    /// Initial refcount is 1 (owned by the V4L2 capture slot until released or re-queued).
    pub fn insert(
        &self,
        image: Arc<OwnedVideoImage>,
        token_fd: BorrowedFd<'_>,
    ) -> Result<u32, String> {
        let id = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let id = alloc_video_id(&mut guard);
            guard.entries.insert(
                id,
                VideoFrameEntry {
                    image,
                    refs: 1,
                    imported_to_gl: false,
                },
            );
            id
        };
        if let Err(err) = self.gpu_registry.register_fd(token_fd, id) {
            self.release(id, None);
            return Err(err);
        }
        Ok(id)
    }

    pub fn inc_ref(&self, handle: u32) -> bool {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = guard.entries.get_mut(&handle) else {
            return false;
        };
        entry.refs = entry.refs.saturating_add(1);
        true
    }

    pub fn release(&self, handle: u32, release_fence: Option<OwnedFd>) {
        let dropped = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(entry) = guard.entries.get_mut(&handle) else {
                return;
            };
            if let Some(fence) = release_fence {
                entry.image.record_release_fence(fence);
            }
            if entry.refs > 1 {
                entry.refs -= 1;
                None
            } else {
                guard
                    .entries
                    .remove(&handle)
                    .map(|e| (e.image, e.imported_to_gl))
            }
        };
        if let Some((img, imported_to_gl)) = dropped {
            self.gpu_registry.remove_handle(handle);
            if imported_to_gl {
                bridge::close_color_buffer(handle);
            }
            drop(img);
        }
    }

    /// Resolves a live video frame handle for lazy import into gfxstream (`ExternalAhbResolver`).
    pub fn resolve_for_gfxstream(
        &self,
        handle: u32,
    ) -> Option<(OwnedAhb, Option<OwnedFd>, u32, u32, u32)> {
        let img = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = guard.entries.get_mut(&handle)?;
            entry.imported_to_gl = true;
            Arc::clone(&entry.image)
        };
        let ahb = img.clone_ahb();
        let desc = ahb.describe();
        let fourcc = if desc.format == HardwareBufferFormat::YCbCr_P010 {
            DRM_FORMAT_P010
        } else {
            DRM_FORMAT_NV12
        };
        Some((
            ahb,
            img.dup_acquire_fence(),
            (img.width.max(1)) as u32,
            (img.height.max(1)) as u32,
            fourcc,
        ))
    }

    pub fn record_release_fence(&self, handle: u32, fence: OwnedFd) {
        if let Some(img) = self.get_image(handle) {
            img.record_release_fence(fence);
        }
    }

    pub fn get_image(&self, handle: u32) -> Option<Arc<OwnedVideoImage>> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.entries.get(&handle).map(|e| Arc::clone(&e.image))
    }

    pub fn acquire_ahb_meta(&self, handle: u32) -> Option<(OwnedAhb, Option<OwnedFd>, i32, ARect)> {
        let img = self.get_image(handle)?;
        Some((
            img.clone_ahb(),
            img.dup_acquire_fence(),
            img.dataspace,
            img.crop,
        ))
    }
}

fn alloc_video_id(inner: &mut StoreInner) -> u32 {
    loop {
        let id = inner.next_id;
        inner.next_id = inner.next_id.checked_add(1).unwrap_or(VIDEO_FRAME_ID_BASE);
        if inner.next_id < VIDEO_FRAME_ID_BASE {
            inner.next_id = VIDEO_FRAME_ID_BASE;
        }
        if !inner.entries.contains_key(&id) {
            return id;
        }
    }
}
