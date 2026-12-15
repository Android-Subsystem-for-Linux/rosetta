//! Tier 1 Android hardware overlay presenter powered by `ASurfaceControl` and atomic
//! `ASurfaceTransaction` commits (zero GPU blit HWC `DEVICE` direct scanout + hardware release fences).

use std::collections::HashMap;
use std::ffi::{CString, c_void};
use std::os::fd::{IntoRawFd, OwnedFd};
use std::ptr::NonNull;
use std::sync::Arc;

use log::{error, warn};
use ndk::hardware_buffer_format::HardwareBufferFormat;

use crate::bridge::{
    ADATASPACE_SRGB, FrameResult, ROSETTA_COMPOSE_DEVICE, ROSETTA_COMPOSE_SOLID_COLOR,
    RosettaComposeLayer,
};
use crate::video::store::is_video_frame_handle;

use super::ahb_2d::{
    ARect, HAL_PIXEL_FORMAT_BGRA_8888, Native2dStore, OwnedAhb, acquire_layer_ahb,
    is_native_2d_handle,
};
use super::native_egl::NativeEglPresenter;
use super::surface_control_api::*;
use super::{FramePresenter, FrameResultFn, MAX_HW_OVERLAY_LAYERS, PresentOutcome, PresenterTier};

struct BufferSlot {
    sc: NonNull<ASurfaceControl>,
    in_tree: bool,
    current_cb: Option<u32>,
    last_geometry: Option<(ARect, ARect, u32)>,
}

fn arect_eq(a: ARect, b: ARect) -> bool {
    a.left == b.left && a.top == b.top && a.right == b.right && a.bottom == b.bottom
}

struct ColorSlot {
    sc: NonNull<ASurfaceControl>,
    in_tree: bool,
}

pub struct SurfaceControlPresenter {
    ahb_2d: Arc<Native2dStore>,
    root_sc: Option<NonNull<ASurfaceControl>>,
    buffer_slots: Vec<BufferSlot>,
    color_slots: Vec<ColorSlot>,
    fallback_slot: Option<BufferSlot>,
    fallback_egl: Option<NativeEglPresenter>,
    window_egl_mode: bool,
}

impl SurfaceControlPresenter {
    pub fn new(ahb_2d: Arc<Native2dStore>) -> Self {
        Self {
            ahb_2d,
            root_sc: None,
            buffer_slots: Vec::new(),
            color_slots: Vec::new(),
            fallback_slot: None,
            fallback_egl: None,
            window_egl_mode: false,
        }
    }

    fn ensure_fallback_egl(&mut self) -> Result<&mut NativeEglPresenter, String> {
        if self.fallback_egl.is_none() {
            self.fallback_egl = Some(NativeEglPresenter::new(Arc::clone(&self.ahb_2d))?);
        }
        Ok(self.fallback_egl.as_mut().expect("initialized above"))
    }

    fn can_present_directly(&self, layers: &[RosettaComposeLayer], fb_w: i32, fb_h: i32) -> bool {
        if layers.len() > MAX_HW_OVERLAY_LAYERS {
            return false;
        }
        let has_color_bounds = api31_color_bounds().is_some();
        let non_ndk_bgra = HardwareBufferFormat::from(HAL_PIXEL_FORMAT_BGRA_8888);
        for layer in layers {
            match layer.compose_mode {
                ROSETTA_COMPOSE_DEVICE => {
                    if layer.cb_handle == 0 {
                        return false;
                    }
                    // Never pass deprecated non-NDK `HAL_PIXEL_FORMAT_BGRA_8888 (5)` AHBs directly
                    // to Android HWC `DEVICE` overlays: vendor HWCs such as Kirin/Mali scan out
                    // format 5 with R/B swapped while SurfaceFlinger GPU `CLIENT` reads BGRA,
                    // causing color flicker. Routing through `present_via_fallback_egl` samples
                    // BGRA accurately in GLES and outputs a standard NDK `R8G8B8A8_UNORM` AHB.
                    if !is_native_2d_handle(layer.cb_handle)
                        && !is_video_frame_handle(layer.cb_handle)
                        && acquire_layer_ahb(&self.ahb_2d, layer.cb_handle)
                            .is_some_and(|acq| acq.ahb.describe().format == non_ndk_bgra)
                    {
                        return false;
                    }
                }
                ROSETTA_COMPOSE_SOLID_COLOR => {
                    if !has_color_bounds
                        && (layer.dst_left != 0
                            || layer.dst_top != 0
                            || layer.dst_right != fb_w
                            || layer.dst_bottom != fb_h)
                    {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        true
    }

    fn ensure_buffer_slot(
        &mut self,
        idx: usize,
        root: NonNull<ASurfaceControl>,
    ) -> Option<&mut BufferSlot> {
        while self.buffer_slots.len() <= idx {
            let n = self.buffer_slots.len();
            let name = CString::new(format!("RosettaLayer-{n}")).ok()?;
            // SAFETY: `root` is a live `ASurfaceControl*` and `name` is NUL-terminated.
            let sc = NonNull::new(unsafe { ASurfaceControl_create(root.as_ptr(), name.as_ptr()) })?;
            self.buffer_slots.push(BufferSlot {
                sc,
                in_tree: true,
                current_cb: None,
                last_geometry: None,
            });
        }
        self.buffer_slots.get_mut(idx)
    }

    fn ensure_color_slot(
        &mut self,
        idx: usize,
        root: NonNull<ASurfaceControl>,
    ) -> Option<&mut ColorSlot> {
        while self.color_slots.len() <= idx {
            let n = self.color_slots.len();
            let name = CString::new(format!("RosettaColor-{n}")).ok()?;
            // SAFETY: `root` is a live `ASurfaceControl*` and `name` is NUL-terminated.
            let sc = NonNull::new(unsafe { ASurfaceControl_create(root.as_ptr(), name.as_ptr()) })?;
            self.color_slots.push(ColorSlot { sc, in_tree: true });
        }
        self.color_slots.get_mut(idx)
    }

    fn ensure_fallback_slot(&mut self, root: NonNull<ASurfaceControl>) -> Option<&mut BufferSlot> {
        if self.fallback_slot.is_none() {
            // SAFETY: `root` is a live `ASurfaceControl*`.
            let sc = NonNull::new(unsafe {
                ASurfaceControl_create(root.as_ptr(), c"RosettaFallback".as_ptr())
            })?;
            self.fallback_slot = Some(BufferSlot {
                sc,
                in_tree: true,
                current_cb: None,
                last_geometry: None,
            });
        }
        self.fallback_slot.as_mut()
    }

    fn detach_unused_slots(
        &mut self,
        tx: *mut ASurfaceTransaction,
        used_buf_slots: &[bool; MAX_HW_OVERLAY_LAYERS],
        used_colors: usize,
        keep_fallback: bool,
        replaced_by_sc: &mut HashMap<usize, u32>,
    ) {
        for (idx, slot) in self.buffer_slots.iter_mut().enumerate() {
            if !used_buf_slots.get(idx).copied().unwrap_or(false) && slot.in_tree {
                // SAFETY: Clearing buffer and reparenting unused child out of tree guarantees
                // immediate AHB drop and release fence delivery in OnComplete.
                unsafe {
                    ASurfaceTransaction_setBuffer(tx, slot.sc.as_ptr(), std::ptr::null_mut(), -1);
                    ASurfaceTransaction_reparent(tx, slot.sc.as_ptr(), std::ptr::null_mut());
                }
                slot.in_tree = false;
                slot.last_geometry = None;
                if let Some(prev) = slot.current_cb.take() {
                    replaced_by_sc.insert(slot.sc.as_ptr() as usize, prev);
                }
            }
        }
        for slot in self.color_slots.iter_mut().skip(used_colors) {
            if slot.in_tree {
                // SAFETY: Reparenting unused solid-color child out of tree.
                unsafe { ASurfaceTransaction_reparent(tx, slot.sc.as_ptr(), std::ptr::null_mut()) };
                slot.in_tree = false;
            }
        }
        if !keep_fallback
            && let Some(fb) = self.fallback_slot.as_mut()
            && fb.in_tree
        {
            // SAFETY: Clearing buffer and reparenting fallback slot out of tree when returning to direct overlays.
            unsafe {
                ASurfaceTransaction_setBuffer(tx, fb.sc.as_ptr(), std::ptr::null_mut(), -1);
                ASurfaceTransaction_reparent(tx, fb.sc.as_ptr(), std::ptr::null_mut());
            }
            fb.in_tree = false;
            fb.current_cb = None;
            fb.last_geometry = None;
        }
    }

    fn present_direct(
        &mut self,
        root: NonNull<ASurfaceControl>,
        seq: u64,
        layers: Vec<RosettaComposeLayer>,
        fb_size: (i32, i32),
        vsync_time_ns: u64,
        on_frame_result: &FrameResultFn,
    ) -> PresentOutcome {
        let (fb_w, fb_h) = fb_size;
        // SAFETY: Creating a new atomic ASurfaceTransaction.
        let tx = unsafe { ASurfaceTransaction_create() };
        if tx.is_null() {
            return PresentOutcome::Immediate(FrameResult::Discarded { seq });
        }

        let mut held_ahbs: Vec<OwnedAhb> = Vec::with_capacity(layers.len());
        let mut replaced_by_sc: HashMap<usize, u32> = HashMap::new();
        let mut used_buf_slots = [false; MAX_HW_OVERLAY_LAYERS];
        let mut color_idx = 0usize;

        for (z_order, layer) in layers.into_iter().enumerate() {
            if layer.dst_right <= layer.dst_left || layer.dst_bottom <= layer.dst_top {
                continue;
            }
            match layer.compose_mode {
                ROSETTA_COMPOSE_DEVICE => {
                    let Some(acquired) = acquire_layer_ahb(&self.ahb_2d, layer.cb_handle) else {
                        warn!(
                            "SurfaceControlPresenter: missing AHB for cb={} (seq={seq})",
                            layer.cb_handle
                        );
                        continue;
                    };
                    let ahb = acquired.ahb;
                    let mut layer = layer;
                    if layer.acquire_fence.is_none() {
                        layer.acquire_fence = acquired.default_acquire_fence;
                    }
                    if let Some(video_ds) = acquired.default_dataspace
                        && (layer.dataspace == 0 || layer.dataspace == ADATASPACE_SRGB)
                    {
                        layer.dataspace = video_ds;
                    }
                    let desc = ahb.describe();
                    let buf_w = (desc.width as i32).max(1);
                    let buf_h = (desc.height as i32).max(1);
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
                    let prev_cb = slot.current_cb.replace(layer.cb_handle);
                    if let Some(prev) = prev_cb
                        && prev != layer.cb_handle
                    {
                        replaced_by_sc.insert(sc as usize, prev);
                    }
                    let geom = (src_rect, dst_rect, layer.transform);
                    let can_partial_damage = was_in_tree
                        && prev_cb.is_some()
                        && slot.last_geometry.is_some_and(|(s, d, t)| {
                            arect_eq(s, src_rect) && arect_eq(d, dst_rect) && t == layer.transform
                        });
                    slot.last_geometry = Some(geom);
                    if !can_partial_damage {
                        layer.damage_rect = None;
                    }

                    // SAFETY: `tx`, `sc`, and `ahb` stay live across `ASurfaceTransaction_apply`.
                    unsafe {
                        apply_buffer_layer_tx(
                            tx,
                            sc,
                            &ahb,
                            (&src_rect, &dst_rect),
                            z_order as i32,
                            layer,
                        );
                    }
                    held_ahbs.push(ahb);
                }
                ROSETTA_COMPOSE_SOLID_COLOR => {
                    let mut layer = layer;
                    if !clip_color_layer_bounds(&mut layer, fb_w, fb_h) {
                        continue;
                    }
                    let Some(slot) = self.ensure_color_slot(color_idx, root) else {
                        error!("ASurfaceControl_create failed for color slot {color_idx}");
                        continue;
                    };
                    color_idx += 1;
                    let sc = slot.sc.as_ptr();
                    if !slot.in_tree {
                        // SAFETY: Reattaching pooled solid-color slot under live `root`.
                        unsafe { ASurfaceTransaction_reparent(tx, sc, root.as_ptr()) };
                        slot.in_tree = true;
                    }
                    // SAFETY: `tx` and `sc` are valid live pointers.
                    unsafe { apply_color_layer_tx(tx, sc, z_order as i32, &layer) };
                }
                _ => {}
            }
        }

        self.detach_unused_slots(tx, &used_buf_slots, color_idx, false, &mut replaced_by_sc);
        Self::apply_transaction(
            tx,
            seq,
            vsync_time_ns,
            replaced_by_sc,
            HashMap::new(),
            on_frame_result,
        );
        drop(held_ahbs);
        PresentOutcome::AsyncDispatched
    }

    fn present_via_fallback_egl(
        &mut self,
        root: NonNull<ASurfaceControl>,
        seq: u64,
        layers: Vec<RosettaComposeLayer>,
        fb_size: (i32, i32),
        vsync_time_ns: u64,
        on_frame_result: &FrameResultFn,
    ) -> PresentOutcome {
        let (fb_w, fb_h) = fb_size;
        let composed = match self.ensure_fallback_egl() {
            Ok(egl) => egl.compose_to_ahb(seq, layers, fb_w, fb_h),
            Err(err) => {
                error!("SurfaceControlPresenter: init fallback NativeEgl failed: {err}");
                return PresentOutcome::Immediate(FrameResult::Discarded { seq });
            }
        };
        let super::native_egl::ComposedAhbFrame {
            ahb,
            acquire_fence: acq_fence,
            release_fences: egl_release_fences,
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
            0,
            true,
            &mut replaced_by_sc,
        );

        let Some(slot) = self.ensure_fallback_slot(root) else {
            // SAFETY: Deleting unused transaction on error.
            unsafe { ASurfaceTransaction_delete(tx) };
            return PresentOutcome::Immediate(FrameResult::Discarded { seq });
        };
        let sc = slot.sc.as_ptr();
        if !slot.in_tree {
            // SAFETY: Reattaching fallback slot under live `root`.
            unsafe { ASurfaceTransaction_reparent(tx, sc, root.as_ptr()) };
            slot.in_tree = true;
        }
        let full = ARect {
            left: 0,
            top: 0,
            right: fb_w,
            bottom: fb_h,
        };
        let acq_fd = acq_fence.map_or(-1, IntoRawFd::into_raw_fd);
        // SAFETY: Submitting composed AHB and its GPU completion fence on `fallback_slot`.
        unsafe {
            ASurfaceTransaction_setBuffer(tx, sc, ahb.as_ndk_ptr(), acq_fd);
            ASurfaceTransaction_setGeometry(tx, sc, &full, &full, 0);
            ASurfaceTransaction_setZOrder(tx, sc, 0);
            ASurfaceTransaction_setBufferAlpha(tx, sc, 1.0);
            ASurfaceTransaction_setBufferTransparency(
                tx,
                sc,
                ASURFACE_TRANSACTION_TRANSPARENCY_OPAQUE,
            );
            ASurfaceTransaction_setBufferDataSpace(tx, sc, ADATASPACE_SRGB as _);
            ASurfaceTransaction_setDamageRegion(tx, sc, std::ptr::null(), 0);
            ASurfaceTransaction_setHdrMetadata_smpte2086(tx, sc, std::ptr::null_mut());
            ASurfaceTransaction_setHdrMetadata_cta861_3(tx, sc, std::ptr::null_mut());
            ASurfaceTransaction_setVisibility(tx, sc, ASURFACE_TRANSACTION_VISIBILITY_SHOW);
        }

        Self::apply_transaction(
            tx,
            seq,
            vsync_time_ns,
            replaced_by_sc,
            egl_release_fences,
            on_frame_result,
        );
        drop(ahb);
        PresentOutcome::AsyncDispatched
    }

    fn apply_transaction(
        tx: *mut ASurfaceTransaction,
        seq: u64,
        fallback_time_ns: u64,
        replaced_by_sc: HashMap<usize, u32>,
        extra_release_fences: HashMap<u32, OwnedFd>,
        on_frame_result: &FrameResultFn,
    ) {
        let ctx = Box::new(OnCompleteContext {
            seq,
            fallback_time_ns,
            replaced_by_sc,
            extra_release_fences,
            on_frame_result: Arc::clone(on_frame_result),
        });
        let raw_ctx = Box::into_raw(ctx).cast::<c_void>();
        // SAFETY: `raw_ctx` transfers ownership to `on_surface_tx_complete`, and optional
        // `raw_commit_ctx` transfers ownership to `on_surface_tx_commit`; SurfaceFlinger invokes
        // each registered callback exactly once per applied transaction.
        unsafe {
            if let Some(set_on_commit) = api31_on_commit() {
                let commit_ctx = Box::new(OnCommitContext {
                    seq,
                    fallback_time_ns,
                    on_frame_result: Arc::clone(on_frame_result),
                });
                let raw_commit_ctx = Box::into_raw(commit_ctx).cast::<c_void>();
                set_on_commit(tx, raw_commit_ctx, Some(on_surface_tx_commit));
            }
            ASurfaceTransaction_setOnComplete(tx, raw_ctx, Some(on_surface_tx_complete));
            ASurfaceTransaction_apply(tx);
            ASurfaceTransaction_delete(tx);
        }
    }
}

impl FramePresenter for SurfaceControlPresenter {
    fn tier(&self) -> PresenterTier {
        PresenterTier::SurfaceControl
    }

    fn attach(&mut self, window: NonNull<c_void>, width: i32, height: i32) -> Result<(), String> {
        self.detach();
        // SAFETY: `window` is a valid live `ANativeWindow*` kept alive until `detach()`.
        let Some(root) = NonNull::new(unsafe {
            ASurfaceControl_createFromWindow(window.as_ptr().cast(), c"RosettaRoot".as_ptr())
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
                if let Some(bounds_api) = api31_color_bounds() {
                    let bounds = ARect {
                        left: 0,
                        top: 0,
                        right: width.max(1),
                        bottom: height.max(1),
                    };
                    (bounds_api.tx_set_crop)(tx, root.as_ptr(), &bounds);
                }
                ASurfaceTransaction_apply(tx);
                ASurfaceTransaction_delete(tx);
            }
        }
        self.root_sc = Some(root);
        Ok(())
    }

    fn detach(&mut self) {
        if let Some(root) = self.root_sc.take() {
            // SAFETY: Atomically detaching root and all children from the window before release.
            unsafe {
                let tx = ASurfaceTransaction_create();
                if !tx.is_null() {
                    for slot in &self.buffer_slots {
                        ASurfaceTransaction_setBuffer(
                            tx,
                            slot.sc.as_ptr(),
                            std::ptr::null_mut(),
                            -1,
                        );
                        ASurfaceTransaction_reparent(tx, slot.sc.as_ptr(), std::ptr::null_mut());
                    }
                    for slot in &self.color_slots {
                        ASurfaceTransaction_reparent(tx, slot.sc.as_ptr(), std::ptr::null_mut());
                    }
                    if let Some(fb) = &self.fallback_slot {
                        ASurfaceTransaction_setBuffer(tx, fb.sc.as_ptr(), std::ptr::null_mut(), -1);
                        ASurfaceTransaction_reparent(tx, fb.sc.as_ptr(), std::ptr::null_mut());
                    }
                    ASurfaceTransaction_reparent(tx, root.as_ptr(), std::ptr::null_mut());
                    ASurfaceTransaction_apply(tx);
                    ASurfaceTransaction_delete(tx);
                }
                for slot in self.buffer_slots.drain(..) {
                    ASurfaceControl_release(slot.sc.as_ptr());
                }
                for slot in self.color_slots.drain(..) {
                    ASurfaceControl_release(slot.sc.as_ptr());
                }
                if let Some(fb) = self.fallback_slot.take() {
                    ASurfaceControl_release(fb.sc.as_ptr());
                }
                ASurfaceControl_release(root.as_ptr());
            }
        }
        self.window_egl_mode = false;
        if let Some(egl) = self.fallback_egl.as_mut() {
            egl.detach();
        }
    }

    fn present(
        &mut self,
        seq: u64,
        layers: Vec<RosettaComposeLayer>,
        width: i32,
        height: i32,
        vsync_time_ns: u64,
        on_frame_result: &FrameResultFn,
    ) -> PresentOutcome {
        if self.window_egl_mode {
            return match self.fallback_egl.as_mut() {
                Some(egl) => {
                    egl.present(seq, layers, width, height, vsync_time_ns, on_frame_result)
                }
                None => PresentOutcome::Immediate(FrameResult::Discarded { seq }),
            };
        }
        let Some(root) = self.root_sc else {
            return PresentOutcome::Immediate(FrameResult::Discarded { seq });
        };
        if width <= 0 || height <= 0 {
            return PresentOutcome::Immediate(FrameResult::Discarded { seq });
        }
        if self.can_present_directly(&layers, width, height) {
            self.present_direct(
                root,
                seq,
                layers,
                (width, height),
                vsync_time_ns,
                on_frame_result,
            )
        } else {
            self.present_via_fallback_egl(
                root,
                seq,
                layers,
                (width, height),
                vsync_time_ns,
                on_frame_result,
            )
        }
    }

    fn evict_handles(&mut self, handles: &[u32]) {
        if let Some(egl) = self.fallback_egl.as_mut() {
            egl.evict_handles(handles);
        }
    }
}

impl Drop for SurfaceControlPresenter {
    fn drop(&mut self) {
        self.detach();
        self.fallback_egl = None;
    }
}
