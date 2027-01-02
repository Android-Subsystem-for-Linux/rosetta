//! Android specialization of [`ImportedAhbStore`] integrating lazy YUV->RGBA8 blitting on
//! `asl-gfx-yuv-blit` for gfxstream GLES `EGLImage` import.

use std::ops::Deref;
use std::os::fd::OwnedFd;
use std::sync::Arc;

use asl_media::ahb_pool::AndroidAhbTransport;
use asl_ndk_compat::ahb::OwnedAhb;
use log::warn;

use crate::bridge;
use crate::pixel::DRM_FORMAT_ABGR8888;
use crate::presenter::ahb_2d::ARect;

use super::blitter::{AndroidYuvBlitter, is_yuv_fourcc};
use super::{ImportedAhbStore, LeasePin, ResolvedGfxstreamAhb};

pub type ExternalLeasePin = LeasePin<AndroidAhbTransport>;

pub struct AcquiredAndroidAhb {
    pub ahb: OwnedAhb,
    pub acquire_fence: Option<OwnedFd>,
    pub dataspace: i32,
    pub crop: ARect,
    pub generation: u64,
    pub pin: ExternalLeasePin,
}

/// Android external AHB store combining [`ImportedAhbStore`] with a lazily-spawned dedicated
/// `asl-gfx-yuv-blit` OS thread for YUV->RGBA8 conversion on gfxstream GLES import.
///
/// Field drop order is significant: `store` drops before `yuv_blitter` so any checked-out
/// `RgbaSlotLease` handles return before the blitter worker joins and tears down `EglBlitter`.
pub struct AndroidImportedAhbStore {
    store: ImportedAhbStore<AndroidAhbTransport>,
    yuv_blitter: AndroidYuvBlitter,
}

impl Deref for AndroidImportedAhbStore {
    type Target = ImportedAhbStore<AndroidAhbTransport>;

    fn deref(&self) -> &Self::Target {
        &self.store
    }
}

impl AndroidImportedAhbStore {
    pub fn new_android() -> Self {
        Self {
            store: ImportedAhbStore::with_transport(
                Arc::new(AndroidAhbTransport),
                bridge::close_color_buffer,
            ),
            yuv_blitter: AndroidYuvBlitter::new(),
        }
    }

    /// Resolves `handle` for lazy gfxstream GLES import.
    ///
    /// Direct RGB AHBs pass through untouched with zero worker startup; YUV AHBs (`NV12`/
    /// `P010`) are asynchronously blitted into a multi-resolution pooled RGBA8 AHB on
    /// `asl-gfx-yuv-blit`, immediately attaching `src_release_fence` to the original YUV lease
    /// and routing subsequent GLES read fences to the RGBA8 pool slot.
    pub fn resolve_for_gfxstream(&self, handle: u32) -> Option<ResolvedGfxstreamAhb<OwnedAhb>> {
        let lease = self.store.begin_gfxstream_resolve(handle)?;
        let width = lease.width.max(1);
        let height = lease.height.max(1);
        if !is_yuv_fourcc(lease.fourcc) {
            return Some((
                lease.handle.clone(),
                lease.dup_acquire_fence(),
                width,
                height,
                lease.fourcc,
            ));
        }

        let blitted = match self.yuv_blitter.blit_to_rgba(
            lease.handle.clone(),
            lease.dup_acquire_fence(),
            width,
            height,
        ) {
            Ok(b) => b,
            Err(err) => {
                warn!("resolve_for_gfxstream YUV blit failed for handle {handle:#x}: {err}");
                self.store.abort_gfxstream_resolve(handle, &lease);
                return None;
            }
        };

        if let Some(src_rel) = blitted.src_release_fence {
            lease.record_release_fence(src_rel);
        }
        let dst_ahb = blitted.slot_lease.handle().clone();
        if let Err(rejected_slot) =
            self.store
                .attach_gl_rgba_slot(handle, &lease, blitted.slot_lease)
        {
            // Entry was released or replaced during blit: keep the in-flight blit write
            // fenced on the returned slot so the pool will not overwrite it early.
            if let Some(dst_acq) = blitted.dst_acquire_fence {
                rejected_slot.record_read_fence(dst_acq);
            }
            return None;
        }
        Some((
            dst_ahb,
            blitted.dst_acquire_fence,
            width,
            height,
            DRM_FORMAT_ABGR8888,
        ))
    }

    pub fn acquire_ahb_meta_pinned(&self, handle: u32) -> Option<AcquiredAndroidAhb> {
        let acquired = self.store.acquire_lease_meta(handle)?;
        let crop = ARect {
            left: acquired.crop[0],
            top: acquired.crop[1],
            right: acquired.crop[2],
            bottom: acquired.crop[3],
        };
        Some(AcquiredAndroidAhb {
            ahb: acquired.handle,
            acquire_fence: acquired.acquire_fence,
            dataspace: acquired.dataspace,
            crop,
            generation: acquired.display_generation,
            pin: acquired.pin,
        })
    }
}
