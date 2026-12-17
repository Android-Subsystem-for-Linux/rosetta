//! Shared handle store mapping `0xC000_0000..=0xFFFF_FFFF` handles to zero-copy hardware-decoded
//! `OwnedVideoImage` frames so V4L2, `KmsServer`, `SurfaceControlPresenter`, and
//! `NativeEglPresenter` share a single refcounted lifetime.

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex};

use ndk::hardware_buffer_format::HardwareBufferFormat;

use crate::bridge;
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
    inner: Mutex<StoreInner>,
}

impl Default for VideoFrameStore {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoFrameStore {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(StoreInner {
                next_id: VIDEO_FRAME_ID_BASE,
                entries: HashMap::new(),
            }),
        }
    }

    /// Registers a freshly acquired video frame with initial refcount 1 (owned by the V4L2 capture
    /// slot until released or re-queued).
    pub fn insert(&self, image: Arc<OwnedVideoImage>) -> u32 {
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
    }

    pub fn inc_ref(&self, handle: u32) -> bool {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = guard.entries.get_mut(&handle) else {
            return false;
        };
        if entry.refs == 0 {
            return false;
        }
        entry.refs = entry.refs.saturating_add(1);
        true
    }

    pub fn release(&self, handle: u32, release_fence: Option<OwnedFd>) {
        enum ReleaseAction {
            None(Option<Arc<OwnedVideoImage>>),
            DropNow(Arc<OwnedVideoImage>),
            CloseGlThenDrop(Option<Arc<OwnedVideoImage>>),
        }

        let action = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(entry) = guard.entries.get_mut(&handle) else {
                return;
            };
            if entry.refs == 0 {
                ReleaseAction::None(release_fence.as_ref().map(|_| Arc::clone(&entry.image)))
            } else if entry.refs > 1 {
                entry.refs -= 1;
                ReleaseAction::None(release_fence.as_ref().map(|_| Arc::clone(&entry.image)))
            } else if entry.imported_to_gl {
                // Two-phase release: keep the entry at `refs == 0` while closing gfxstream's
                // ColorBuffer so any in-flight `ensureExternalColorBufferLocked` ->
                // `notifyExternalAhbReleaseFence` serialized ahead of `close_color_buffer` still
                // attaches its blit release fence before `OwnedVideoImage::drop`.
                entry.refs = 0;
                ReleaseAction::CloseGlThenDrop(
                    release_fence.as_ref().map(|_| Arc::clone(&entry.image)),
                )
            } else {
                guard
                    .entries
                    .remove(&handle)
                    .map_or(ReleaseAction::None(None), |e| {
                        ReleaseAction::DropNow(e.image)
                    })
            }
        };

        match action {
            ReleaseAction::None(img) => {
                if let (Some(img), Some(fence)) = (img, release_fence) {
                    img.record_release_fence(fence);
                }
            }
            ReleaseAction::DropNow(img) => {
                if let Some(fence) = release_fence {
                    img.record_release_fence(fence);
                }
                drop(img);
            }
            ReleaseAction::CloseGlThenDrop(img_for_fence) => {
                if let (Some(img), Some(fence)) = (img_for_fence, release_fence) {
                    img.record_release_fence(fence);
                }
                bridge::close_color_buffer(handle);
                let img = {
                    let mut guard = self
                        .inner
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.entries.remove(&handle).map(|e| e.image)
                };
                drop(img);
            }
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
            let entry = guard.entries.get_mut(&handle).filter(|e| e.refs > 0)?;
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

    /// Records a release fence for `handle`, including entries currently in two-phase GL teardown
    /// (`refs == 0`) so late blit fences from gfxstream are never dropped before `AImage_deleteAsync`.
    pub fn record_release_fence(&self, handle: u32, fence: OwnedFd) {
        let img = {
            let guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.entries.get(&handle).map(|e| Arc::clone(&e.image))
        };
        if let Some(img) = img {
            img.record_release_fence(fence);
        }
    }

    pub fn get_image(&self, handle: u32) -> Option<Arc<OwnedVideoImage>> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .entries
            .get(&handle)
            .filter(|e| e.refs > 0)
            .map(|e| Arc::clone(&e.image))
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
