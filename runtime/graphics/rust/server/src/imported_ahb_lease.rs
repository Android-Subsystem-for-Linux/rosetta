//! Refcounted per-generation AHB lease lifetime and fence merging for `ImportedAhbStore`.

use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex, Weak};

use asl_media::ahb_pool::{AhbPoolReceiver, AhbTransport};
use asl_media::sync_fence::merge_fences_or_wait;
use rustix::io::fcntl_dupfd_cloexec;

use crate::pixel::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ABGR2101010, DRM_FORMAT_ABGR16161616F, DRM_FORMAT_ARGB8888,
    DRM_FORMAT_NV12, DRM_FORMAT_P010, DRM_FORMAT_XBGR8888,
};
use crate::util::MutexUnpoisonExt;

const FENCE_FALLBACK_TIMEOUT_MS: i32 = 2_000;

const AHB_FMT_RGBA_8888: u32 = 1;
const AHB_FMT_RGBX_8888: u32 = 2;
const AHB_FMT_BGRA_8888: u32 = 5;
const AHB_FMT_RGBA_FP16: u32 = 0x16;
const AHB_FMT_YCBCR_420_888: u32 = 0x23;
const AHB_FMT_RGBA_1010102: u32 = 0x2b;
const AHB_FMT_YCBCR_P010: u32 = 0x36;

pub(super) type LeaseKey = (u64, u64, u64, u64);

/// Converts an Android `AHardwareBuffer_Format` code into a DRM FourCC code,
/// returning `Err(format)` for unsupported or unknown formats.
pub(crate) fn ahb_format_to_drm_fourcc(format: u32) -> Result<u32, u32> {
    match format {
        AHB_FMT_RGBA_8888 => Ok(DRM_FORMAT_ABGR8888),
        AHB_FMT_RGBX_8888 => Ok(DRM_FORMAT_XBGR8888),
        AHB_FMT_BGRA_8888 => Ok(DRM_FORMAT_ARGB8888),
        AHB_FMT_RGBA_FP16 => Ok(DRM_FORMAT_ABGR16161616F),
        AHB_FMT_YCBCR_420_888 => Ok(DRM_FORMAT_NV12),
        AHB_FMT_RGBA_1010102 => Ok(DRM_FORMAT_ABGR2101010),
        AHB_FMT_YCBCR_P010 => Ok(DRM_FORMAT_P010),
        other => Err(other),
    }
}

pub(super) fn merge_optional_fences(
    first: Option<OwnedFd>,
    second: Option<OwnedFd>,
) -> Option<OwnedFd> {
    asl_media::sync_fence::merge_optional_fences(first, second, FENCE_FALLBACK_TIMEOUT_MS)
}

pub(super) struct LeaseInner<T: AhbTransport> {
    pub(super) receiver: Weak<AhbPoolReceiver<T>>,
    pub(super) peer_channel_id: u64,
    pub(super) pool_id: u64,
    pub(super) buf_id: u64,
    pub(super) lease_generation: u64,
    pub(super) display_generation: u64,
    pub(super) handle: T::Handle,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) fourcc: u32,
    pub(super) crop: [i32; 4],
    pub(super) dataspace: i32,
    pub(super) acquire_fence: Option<OwnedFd>,
    pub(super) release_fence: Mutex<Option<OwnedFd>>,
}

impl<T: AhbTransport> LeaseInner<T> {
    pub(super) fn dup_acquire_fence(&self) -> Option<OwnedFd> {
        self.acquire_fence
            .as_ref()
            .and_then(|fd| fcntl_dupfd_cloexec(fd, 0).ok())
    }

    pub(super) fn record_release_fence(&self, fence: OwnedFd) {
        let mut guard = self.release_fence.lock_unpoison();
        let merged = match guard.take() {
            Some(existing) => merge_fences_or_wait(existing, fence, FENCE_FALLBACK_TIMEOUT_MS),
            None => fence,
        };
        *guard = Some(merged);
    }

    pub(super) fn matches_lease(&self, key: LeaseKey) -> bool {
        (
            self.peer_channel_id,
            self.pool_id,
            self.buf_id,
            self.lease_generation,
        ) == key
    }
}

impl<T: AhbTransport> Drop for LeaseInner<T> {
    fn drop(&mut self) {
        let fence = self.release_fence.lock_unpoison().take();
        if let Some(receiver) = self.receiver.upgrade() {
            let _ = receiver.release_lease(
                self.peer_channel_id,
                self.pool_id,
                self.buf_id,
                self.lease_generation,
                fence,
            );
        }
    }
}

/// RAII pin keeping one generation of an imported external AHB lease alive across async
/// SurfaceFlinger / GLES presentation until its hardware release fence arrives.
pub struct LeasePin<T: AhbTransport>(pub(super) Arc<LeaseInner<T>>);

impl<T: AhbTransport> Clone for LeasePin<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T: AhbTransport> LeasePin<T> {
    pub fn display_generation(&self) -> u64 {
        self.0.display_generation
    }

    pub fn record_release_fence(&self, fence: OwnedFd) {
        self.0.record_release_fence(fence);
    }
}

/// Snapshot of an imported external AHB handle resolved for presentation.
pub struct AcquiredLease<T: AhbTransport> {
    pub handle: T::Handle,
    pub acquire_fence: Option<OwnedFd>,
    pub dataspace: i32,
    pub crop: [i32; 4],
    pub display_generation: u64,
    pub pin: LeasePin<T>,
}
