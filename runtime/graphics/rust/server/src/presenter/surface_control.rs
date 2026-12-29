//! Tier 1 Android hardware overlay presenter powered by `ASurfaceControl` and atomic
//! `ASurfaceTransaction` commits (zero GPU blit HWC `DEVICE` direct scanout + hardware release fences).

use std::collections::HashMap;
use std::ptr::NonNull;
use std::sync::Arc;

use asl_ndk_compat::ahb::OwnedAhb;
use log::{error, warn};

use crate::bridge::{ADATASPACE_SRGB, AslComposeLayer, FrameResult};
use crate::imported_ahb::{ExternalLeasePin, is_external_ahb_handle};
use crate::viewport::apply_viewport_layers;

use super::ahb_2d::{Native2dStore, acquire_layer_ahb, is_native_2d_handle};
use super::egl_shader::ReleaseFenceSlot;
use super::native_egl::NativeEglPresenter;
use super::surface_control_api::*;
use super::surface_control_slots::{BufferSlot, Cached3dAhb};
use super::{
    FramePresenter, FrameResultFn, MAX_HW_OVERLAY_LAYERS, PresentOutcome, PresentTarget,
    PresenterTier,
};

struct ResolvedLayerAhb {
    ahb: OwnedAhb,
    width: i32,
    height: i32,
    generation: u64,
    lease_pin: Option<ExternalLeasePin>,
}

pub struct SurfaceControlPresenter {
    ahb_2d: Arc<Native2dStore>,
    root_sc: Option<NonNull<ASurfaceControl>>,
    pub(super) buffer_slots: Vec<BufferSlot>,
    pub(super) fallback_slot: Option<BufferSlot>,
    pub(super) fallback_release_slot: Option<ReleaseFenceSlot>,
    pub(super) ahb_cache: HashMap<u32, Cached3dAhb>,
    fallback_egl: Option<NativeEglPresenter>,
    window_egl_mode: bool,
    voted_frame_rate_hz: Option<f32>,
}

impl SurfaceControlPresenter {
    pub fn new(ahb_2d: Arc<Native2dStore>) -> Self {
        Self {
            ahb_2d,
            root_sc: None,
            buffer_slots: Vec::new(),
            fallback_slot: None,
            fallback_release_slot: None,
            ahb_cache: HashMap::new(),
            fallback_egl: None,
            window_egl_mode: false,
            voted_frame_rate_hz: None,
        }
    }

    fn ensure_fallback_egl(&mut self) -> Result<&mut NativeEglPresenter, String> {
        if self.fallback_egl.is_none() {
            self.fallback_egl = Some(NativeEglPresenter::new(Arc::clone(&self.ahb_2d))?);
        }
        Ok(self.fallback_egl.as_mut().expect("initialized above"))
    }

    fn can_present_directly(&mut self, layers: &[AslComposeLayer], seq: u64) -> bool {
        if layers.len() > MAX_HW_OVERLAY_LAYERS {
            return false;
        }
        for layer in layers {
            if layer.cb_handle == 0 {
                return false;
            }
            // Never pass deprecated non-NDK `HAL_PIXEL_FORMAT_BGRA_8888 (5)` AHBs directly
            // to Android HWC `DEVICE` overlays: vendor HWCs such as Kirin/Mali scan out
            // format 5 with R/B swapped while SurfaceFlinger GPU `CLIENT` reads BGRA,
            // causing color flicker. Routing through `present_via_fallback_egl` samples
            // BGRA accurately in GLES and outputs a standard NDK `R8G8B8A8_UNORM` AHB.
            if !is_native_2d_handle(layer.cb_handle)
                && !is_external_ahb_handle(layer.cb_handle)
                && self
                    .resolve_3d_ahb(layer.cb_handle, seq)
                    .is_some_and(|cached| cached.is_non_ndk_bgra)
            {
                return false;
            }
        }
        true
    }

    fn resolve_layer_ahb(
        &mut self,
        layer: &mut AslComposeLayer,
        seq: u64,
    ) -> Option<ResolvedLayerAhb> {
        if layer.dst_right <= layer.dst_left || layer.dst_bottom <= layer.dst_top {
            return None;
        }
        if !is_native_2d_handle(layer.cb_handle) && !is_external_ahb_handle(layer.cb_handle) {
            let Some(cached) = self.resolve_3d_ahb(layer.cb_handle, seq) else {
                warn!(
                    "SurfaceControlPresenter: missing 3D AHB for cb={} (seq={seq})",
                    layer.cb_handle
                );
                return None;
            };
            return Some(ResolvedLayerAhb {
                ahb: cached.ahb.clone(),
                width: cached.width,
                height: cached.height,
                generation: 0,
                lease_pin: None,
            });
        }
        let Some(acquired) = acquire_layer_ahb(&self.ahb_2d, layer.cb_handle) else {
            warn!(
                "SurfaceControlPresenter: missing AHB for cb={} (seq={seq})",
                layer.cb_handle
            );
            return None;
        };
        if layer.acquire_fence.is_none() {
            layer.acquire_fence = acquired.default_acquire_fence;
        }
        if let Some(ext_ds) = acquired.default_dataspace
            && (layer.dataspace == 0 || layer.dataspace == ADATASPACE_SRGB)
        {
            layer.dataspace = ext_ds;
        }
        let desc = acquired.ahb.describe();
        let buf_w = (desc.width as i32).max(1);
        let buf_h = (desc.height as i32).max(1);
        if let Some(crop) = acquired.default_crop {
            layer.apply_crop(crop, buf_w, buf_h);
        }
        Some(ResolvedLayerAhb {
            ahb: acquired.ahb,
            width: buf_w,
            height: buf_h,
            generation: acquired.ahb_generation,
            lease_pin: acquired.lease_pin,
        })
    }

    fn present_direct(
        &mut self,
        root: NonNull<ASurfaceControl>,
        seq: u64,
        layers: Vec<AslComposeLayer>,
        target: PresentTarget,
        vsync_time_ns: u64,
        on_frame_result: &FrameResultFn,
    ) -> PresentOutcome {
        let (fb_w, fb_h) = (target.surface_width, target.surface_height);
        let layers = apply_viewport_layers(
            layers,
            target.kms_width,
            target.kms_height,
            fb_w,
            fb_h,
            target.viewport,
        );
        let mut held_ahbs = Vec::with_capacity(layers.len());
        let Some(tx) = SurfaceTransaction::new() else {
            return PresentOutcome::Immediate(FrameResult::Discarded { seq });
        };
        let mut replaced_by_sc = HashMap::new();
        let mut used_buf_slots = [false; MAX_HW_OVERLAY_LAYERS];

        for (z_order, mut layer) in layers.into_iter().enumerate() {
            let Some(resolved) = self.resolve_layer_ahb(&mut layer, seq) else {
                continue;
            };
            let Some((src_rect, dst_rect, was_clipped)) =
                clip_buffer_layer_rects(&layer, resolved.width, resolved.height, fb_w, fb_h)
            else {
                continue;
            };
            let Some(slot) = self.acquire_buffer_slot(layer.plane_id, root, &mut used_buf_slots)
            else {
                continue;
            };

            let sc = slot.sc.as_ptr();
            let can_partial_damage = slot.bind_layer(
                &tx,
                root,
                (layer.cb_handle, resolved.generation),
                resolved.lease_pin,
                (src_rect, dst_rect),
                &mut replaced_by_sc,
            );
            if was_clipped || !can_partial_damage {
                layer.damage_rect = None;
            }

            // SAFETY: `sc` is live and `resolved.ahb` stays in `held_ahbs` across `tx.apply()`.
            unsafe {
                apply_buffer_layer_tx(
                    &tx,
                    sc,
                    &resolved.ahb,
                    (&src_rect, &dst_rect),
                    layer.acquire_fence.take(),
                    Some((z_order as i32, &layer)),
                );
            }
            held_ahbs.push(resolved.ahb);
        }

        let fallback_release =
            self.detach_unused_slots(&tx, &used_buf_slots, false, &mut replaced_by_sc);
        apply_transaction(
            tx,
            seq,
            vsync_time_ns,
            replaced_by_sc,
            fallback_release,
            on_frame_result,
        );
        drop(held_ahbs);
        PresentOutcome::AsyncDispatched
    }

    fn present_via_fallback_egl(
        &mut self,
        root: NonNull<ASurfaceControl>,
        seq: u64,
        layers: Vec<AslComposeLayer>,
        target: PresentTarget,
        vsync_time_ns: u64,
        on_frame_result: &FrameResultFn,
    ) -> PresentOutcome {
        let (kms_w, kms_h) = (target.kms_width, target.kms_height);
        let (surface_w, surface_h) = (target.surface_width, target.surface_height);
        // Allocate the fallback SurfaceControl BEFORE composing or mutating slot tree state so
        // an unapplied transaction can never leave `in_tree` / `current_cb` out of sync.
        if self.ensure_fallback_slot(root).is_none() {
            error!("ASurfaceControl_create failed for fallback slot");
            return PresentOutcome::Immediate(FrameResult::Discarded { seq });
        }

        // Compose the offscreen AHB at guest CRTC resolution `(kms_w, kms_h)` (e.g. ~24 MiB for
        // 1080p Fit on a 4K surface instead of ~95 MiB) and upscale to `(surface_w, surface_h)` in
        // HWC via `ASurfaceTransaction_setGeometry`.
        let layers = apply_viewport_layers(layers, kms_w, kms_h, kms_w, kms_h, target.viewport);
        let super::native_egl::ComposedAhbFrame {
            ahb,
            acquire_fence,
            target_release_slot,
        } = match self
            .ensure_fallback_egl()
            .and_then(|egl| egl.compose_to_ahb(seq, layers, kms_w, kms_h))
        {
            Ok(res) => res,
            Err(err) => {
                error!("SurfaceControlPresenter: fallback EGL compose failed: {err}");
                return PresentOutcome::Immediate(FrameResult::Discarded { seq });
            }
        };

        let Some(tx) = SurfaceTransaction::new() else {
            return PresentOutcome::Immediate(FrameResult::Discarded { seq });
        };

        let mut replaced_by_sc = HashMap::new();
        self.detach_unused_slots(
            &tx,
            &[false; MAX_HW_OVERLAY_LAYERS],
            true,
            &mut replaced_by_sc,
        );

        let slot = self.fallback_slot.as_mut().expect("ensured above");
        let sc = slot.sc.as_ptr();
        slot.ensure_in_tree(&tx, root);
        let prev_fallback_release = self
            .fallback_release_slot
            .replace(target_release_slot)
            .map(|release_slot| (sc as usize, release_slot));

        let (src, dst) = (origin_rect(kms_w, kms_h), origin_rect(surface_w, surface_h));
        // SAFETY: `sc` is live and `ahb` stays alive across `tx.apply()`.
        unsafe { apply_buffer_layer_tx(&tx, sc, &ahb, (&src, &dst), acquire_fence, None) };

        apply_transaction(
            tx,
            seq,
            vsync_time_ns,
            replaced_by_sc,
            prev_fallback_release,
            on_frame_result,
        );
        drop(ahb);
        PresentOutcome::AsyncDispatched
    }
}

impl FramePresenter for SurfaceControlPresenter {
    fn tier(&self) -> PresenterTier {
        PresenterTier::SurfaceControl
    }

    fn needs_choreographer_pacing(&self) -> bool {
        self.window_egl_mode
    }

    fn attach(
        &mut self,
        window: NonNull<ndk_sys::ANativeWindow>,
        width: i32,
        height: i32,
    ) -> Result<(), String> {
        self.detach();
        // SAFETY: `window` is a valid live `ANativeWindow*` kept alive until `detach()`.
        let Some(root) = NonNull::new(unsafe {
            ASurfaceControl_createFromWindow(window.as_ptr(), c"AslRoot".as_ptr())
        }) else {
            // Non-SurfaceFlinger windows (e.g. app-side SurfaceTexture) have no parent SurfaceControl.
            warn!(
                "ASurfaceControl_createFromWindow({width}x{height}) returned null; \
                 presenting this window via NativeEgl fallback"
            );
            self.ensure_fallback_egl()?.attach(window, width, height)?;
            self.window_egl_mode = true;
            return Ok(());
        };

        if let Some(tx) = SurfaceTransaction::new() {
            let bounds = origin_rect(width.max(1), height.max(1));
            // SAFETY: `tx` and `root` are live; initializing visibility and API 31+ clip bounds.
            unsafe {
                ASurfaceTransaction_setVisibility(
                    tx.as_ptr(),
                    root.as_ptr(),
                    ASURFACE_TRANSACTION_VISIBILITY_SHOW,
                );
                asl_ndk_compat::surface_control::set_crop(tx.as_ptr(), root.as_ptr(), &bounds);
            }
            tx.apply();
        }
        self.root_sc = Some(root);
        Ok(())
    }

    fn detach(&mut self) {
        if let Some(root) = self.root_sc.take() {
            self.detach_all_controls(root);
        }
        self.fallback_release_slot = None;
        self.ahb_cache.clear();
        self.window_egl_mode = false;
        self.voted_frame_rate_hz = None;
        if let Some(egl) = self.fallback_egl.as_mut() {
            egl.detach();
        }
    }

    fn present(
        &mut self,
        seq: u64,
        layers: Vec<AslComposeLayer>,
        target: PresentTarget,
        vsync_time_ns: u64,
        on_frame_result: &FrameResultFn,
    ) -> PresentOutcome {
        if self.window_egl_mode {
            return match self.fallback_egl.as_mut() {
                Some(egl) => egl.present(seq, layers, target, vsync_time_ns, on_frame_result),
                None => PresentOutcome::Immediate(FrameResult::Discarded { seq }),
            };
        }
        let Some(root) = self.root_sc else {
            return PresentOutcome::Immediate(FrameResult::Discarded { seq });
        };
        if target.kms_width <= 0
            || target.kms_height <= 0
            || target.surface_width <= 0
            || target.surface_height <= 0
        {
            return PresentOutcome::Immediate(FrameResult::Discarded { seq });
        }
        if self.can_present_directly(&layers, seq) {
            self.present_direct(root, seq, layers, target, vsync_time_ns, on_frame_result)
        } else {
            self.present_via_fallback_egl(root, seq, layers, target, vsync_time_ns, on_frame_result)
        }
    }

    fn evict_handles(&mut self, handles: &[u32]) {
        self.evict_cached_3d(handles);
        if let Some(egl) = self.fallback_egl.as_mut() {
            egl.evict_handles(handles);
        }
    }

    fn set_frame_rate(&mut self, frame_rate_hz: f32) {
        if self.window_egl_mode || self.voted_frame_rate_hz == Some(frame_rate_hz) {
            return;
        }
        let Some(root) = self.root_sc else {
            return;
        };
        if let Some(tx) = SurfaceTransaction::new() {
            // SAFETY: `tx` and `root` are live; applying a frame-rate vote onto `root`.
            unsafe {
                asl_ndk_compat::surface_control::set_frame_rate(
                    tx.as_ptr(),
                    root.as_ptr(),
                    frame_rate_hz,
                );
            }
            tx.apply();
        }
        self.voted_frame_rate_hz = Some(frame_rate_hz);
    }
}

impl Drop for SurfaceControlPresenter {
    fn drop(&mut self) {
        self.detach();
        self.fallback_egl = None;
    }
}
