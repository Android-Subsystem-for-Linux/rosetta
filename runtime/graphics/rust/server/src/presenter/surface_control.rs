//! Tier 1 Android hardware overlay presenter powered by `ASurfaceControl` and atomic
//! `ASurfaceTransaction` commits (zero GPU blit HWC `DEVICE` direct scanout + hardware release fences).

use std::collections::HashMap;
use std::os::fd::IntoRawFd;
use std::ptr::NonNull;
use std::sync::Arc;

use asl_ndk_compat::ahb::OwnedAhb;
use log::{error, warn};

use crate::bridge::{ADATASPACE_SRGB, AslComposeLayer, FrameResult};
use crate::imported_ahb::{ExternalLeasePin, is_external_ahb_handle};
use crate::viewport::{apply_external_crop, apply_viewport_layers};

use super::ahb_2d::{ARect, Native2dStore, acquire_layer_ahb, is_native_2d_handle};
use super::egl_shader::ReleaseFenceSlot;
use super::native_egl::NativeEglPresenter;
use super::surface_control_api::*;
use super::surface_control_slots::{BufferSlot, Cached3dAhb, arect_eq};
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
            let (sl, st, sr, sb) = apply_external_crop(
                (
                    layer.src_left,
                    layer.src_top,
                    layer.src_right,
                    layer.src_bottom,
                ),
                crop,
                buf_w,
                buf_h,
            );
            layer.src_left = sl;
            layer.src_top = st;
            layer.src_right = sr;
            layer.src_bottom = sb;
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
        // SAFETY: Creating a new atomic ASurfaceTransaction.
        let tx = unsafe { ASurfaceTransaction_create() };
        if tx.is_null() {
            return PresentOutcome::Immediate(FrameResult::Discarded { seq });
        }

        let mut held_ahbs: Vec<OwnedAhb> = Vec::with_capacity(layers.len());
        let mut replaced_by_sc: HashMap<usize, ExternalLeasePin> = HashMap::new();
        let mut used_buf_slots = [false; MAX_HW_OVERLAY_LAYERS];

        for (z_order, mut layer) in layers.into_iter().enumerate() {
            if layer.dst_right <= layer.dst_left || layer.dst_bottom <= layer.dst_top {
                continue;
            }
            let Some(resolved) = self.resolve_layer_ahb(&mut layer, seq) else {
                continue;
            };
            let ResolvedLayerAhb {
                ahb,
                width: buf_w,
                height: buf_h,
                generation: ahb_gen,
                lease_pin,
            } = resolved;
            let Some((src_rect, dst_rect, was_clipped)) =
                clip_buffer_layer_rects(&layer, buf_w, buf_h, fb_w, fb_h)
            else {
                continue;
            };
            if was_clipped {
                layer.damage_rect = None;
            }
            let preferred_slot = (layer.plane_id as usize).min(MAX_HW_OVERLAY_LAYERS - 1);
            let slot_idx = if !used_buf_slots[preferred_slot] {
                preferred_slot
            } else if let Some(free) = used_buf_slots.iter().position(|&u| !u) {
                free
            } else {
                continue;
            };
            let Some(slot) = self.ensure_buffer_slot(slot_idx, root) else {
                error!("ASurfaceControl_create failed for buffer slot {slot_idx}");
                continue;
            };
            used_buf_slots[slot_idx] = true;

            let sc = slot.sc.as_ptr();
            let was_in_tree = slot.in_tree;
            if !slot.in_tree {
                // SAFETY: Reattaching pooled child slot under live `root`.
                unsafe { ASurfaceTransaction_reparent(tx, sc, root.as_ptr()) };
                slot.in_tree = true;
            }
            let next_key = (layer.cb_handle, ahb_gen);
            let prev_cb = slot.current_cb.replace(next_key);
            let prev_lease = std::mem::replace(&mut slot.current_lease, lease_pin);
            if let Some(prev) = prev_cb
                && prev != next_key
                && let Some(pin) = prev_lease
            {
                replaced_by_sc.insert(sc as usize, pin);
            }
            let geom = (src_rect, dst_rect);
            let can_partial_damage = was_in_tree
                && prev_cb.is_some()
                && slot
                    .last_geometry
                    .is_some_and(|(s, d)| arect_eq(s, src_rect) && arect_eq(d, dst_rect));
            slot.last_geometry = Some(geom);
            if !can_partial_damage {
                layer.damage_rect = None;
            }

            // SAFETY: `tx`, `sc`, and `ahb` stay live across `ASurfaceTransaction_apply`.
            unsafe {
                apply_buffer_layer_tx(tx, sc, &ahb, (&src_rect, &dst_rect), z_order as i32, layer);
            }
            held_ahbs.push(ahb);
        }

        let fallback_release =
            self.detach_unused_slots(tx, &used_buf_slots, false, &mut replaced_by_sc);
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
        let composed = match self.ensure_fallback_egl() {
            Ok(egl) => egl.compose_to_ahb(seq, layers, kms_w, kms_h),
            Err(err) => {
                error!("SurfaceControlPresenter: init fallback NativeEgl failed: {err}");
                return PresentOutcome::Immediate(FrameResult::Discarded { seq });
            }
        };
        let super::native_egl::ComposedAhbFrame {
            ahb,
            acquire_fence: acq_fence,
            target_release_slot,
        } = match composed {
            Ok(res) => res,
            Err(err) => {
                error!("SurfaceControlPresenter: fallback compose_to_ahb failed: {err}");
                return PresentOutcome::Immediate(FrameResult::Discarded { seq });
            }
        };

        // SAFETY: Creating atomic transaction for the composed fallback buffer.
        let tx = unsafe { ASurfaceTransaction_create() };
        if tx.is_null() {
            return PresentOutcome::Immediate(FrameResult::Discarded { seq });
        }

        let mut replaced_by_sc = HashMap::new();
        self.detach_unused_slots(
            tx,
            &[false; MAX_HW_OVERLAY_LAYERS],
            true,
            &mut replaced_by_sc,
        );

        let slot = self.fallback_slot.as_mut().expect("ensured above");
        let sc = slot.sc.as_ptr();
        if !slot.in_tree {
            // SAFETY: Reattaching fallback slot under live `root`.
            unsafe { ASurfaceTransaction_reparent(tx, sc, root.as_ptr()) };
            slot.in_tree = true;
        }
        let prev_fallback_release = self
            .fallback_release_slot
            .replace(target_release_slot)
            .map(|release_slot| (sc as usize, release_slot));

        let src = ARect {
            left: 0,
            top: 0,
            right: kms_w,
            bottom: kms_h,
        };
        let dst = ARect {
            left: 0,
            top: 0,
            right: surface_w,
            bottom: surface_h,
        };
        let acq_fd = acq_fence.map_or(-1, IntoRawFd::into_raw_fd);
        // SAFETY: Submitting composed AHB and its GPU completion fence on `fallback_slot`.
        unsafe {
            ASurfaceTransaction_setBuffer(tx, sc, ahb.as_ptr(), acq_fd);
            ASurfaceTransaction_setGeometry(tx, sc, &src, &dst, 0);
            ASurfaceTransaction_setZOrder(tx, sc, 0);
            ASurfaceTransaction_setBufferAlpha(tx, sc, 1.0);
            ASurfaceTransaction_setBufferTransparency(
                tx,
                sc,
                ASURFACE_TRANSACTION_TRANSPARENCY_OPAQUE,
            );
            ASurfaceTransaction_setBufferDataSpace(tx, sc, ADATASPACE_SRGB as _);
            ASurfaceTransaction_setDamageRegion(tx, sc, std::ptr::null(), 0);
            ASurfaceTransaction_setVisibility(tx, sc, ASURFACE_TRANSACTION_VISIBILITY_SHOW);
        }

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

        // SAFETY: Initializing root visibility and optional API 31+ clip bounds.
        unsafe {
            let tx = ASurfaceTransaction_create();
            if !tx.is_null() {
                ASurfaceTransaction_setVisibility(
                    tx,
                    root.as_ptr(),
                    ASURFACE_TRANSACTION_VISIBILITY_SHOW,
                );
                let bounds = asl_ndk_compat::surface_control::Rect {
                    left: 0,
                    top: 0,
                    right: width.max(1),
                    bottom: height.max(1),
                };
                asl_ndk_compat::surface_control::set_crop(tx, root.as_ptr(), &bounds);
                ASurfaceTransaction_apply(tx);
                ASurfaceTransaction_delete(tx);
            }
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
        // SAFETY: Applying a lightweight frame-rate vote transaction onto live `root`.
        unsafe {
            let tx = ASurfaceTransaction_create();
            if !tx.is_null() {
                asl_ndk_compat::surface_control::set_frame_rate(tx, root.as_ptr(), frame_rate_hz);
                ASurfaceTransaction_apply(tx);
                ASurfaceTransaction_delete(tx);
            }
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
