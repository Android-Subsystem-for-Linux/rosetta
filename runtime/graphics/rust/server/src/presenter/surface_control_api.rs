//! NDK API 29 `ASurfaceControl` / `ASurfaceTransaction` bindings generated from NDK headers via
//! `bindgen` and layer transaction helpers. Post-API-29 `ASurfaceTransaction` extensions live in
//! `asl_ndk_compat::surface_control`.

use std::collections::HashMap;
use std::ffi::c_void;
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
use std::ptr::NonNull;
use std::sync::Arc;

use asl_ndk_compat::ahb::OwnedAhb;

use crate::bridge::{ADATASPACE_SRGB, ASL_BLEND_NONE, AslComposeLayer, FrameResult};
use crate::imported_ahb::ExternalLeasePin;
use crate::util::MutexUnpoisonExt;
use crate::viewport::{LayerGeometry, clip_layer_to_bounds};

use super::FrameResultFn;
use super::ahb_2d::ARect;
use super::egl_shader::ReleaseFenceSlot;

pub(super) use asl_ndk_compat::surface_control::SurfaceTransaction;
pub(super) use asl_ndk_compat::surface_control::sys::{
    ASURFACE_TRANSACTION_TRANSPARENCY_OPAQUE, ASURFACE_TRANSACTION_TRANSPARENCY_TRANSLUCENT,
    ASURFACE_TRANSACTION_VISIBILITY_SHOW, ASurfaceControl, ASurfaceControl_create,
    ASurfaceControl_createFromWindow, ASurfaceControl_release, ASurfaceTransaction_reparent,
    ASurfaceTransaction_setBuffer, ASurfaceTransaction_setBufferAlpha,
    ASurfaceTransaction_setBufferDataSpace, ASurfaceTransaction_setBufferTransparency,
    ASurfaceTransaction_setDamageRegion, ASurfaceTransaction_setGeometry,
    ASurfaceTransaction_setOnComplete, ASurfaceTransaction_setVisibility,
    ASurfaceTransaction_setZOrder, ASurfaceTransactionStats,
    ASurfaceTransactionStats_getASurfaceControls, ASurfaceTransactionStats_getLatchTime,
    ASurfaceTransactionStats_getPresentFenceFd, ASurfaceTransactionStats_getPreviousReleaseFenceFd,
    ASurfaceTransactionStats_releaseASurfaceControls,
};

pub(super) struct OnCommitContext {
    pub(super) seq: u64,
    pub(super) fallback_time_ns: u64,
    pub(super) on_frame_result: FrameResultFn,
}

/// Callback invoked once by SurfaceFlinger when an applied `ASurfaceTransaction` is latched for
/// presentation (API 31+, fires before `OnComplete`). Present and release fences are not valid here.
///
/// # Safety
/// `context` must be a non-null pointer allocated via `Box::into_raw(Box<OnCommitContext>)`.
pub(super) unsafe extern "C" fn on_surface_tx_commit(
    context: *mut c_void,
    stats: *mut ASurfaceTransactionStats,
) {
    if context.is_null() {
        return;
    }
    // SAFETY: `context` was allocated by `Box::into_raw` and is invoked once by SurfaceFlinger.
    let ctx = unsafe { Box::from_raw(context.cast::<OnCommitContext>()) };
    let vsync_time_ns = if !stats.is_null() {
        // SAFETY: `ASurfaceTransactionStats_getLatchTime` is valid during `OnCommit`.
        let latch = unsafe { ASurfaceTransactionStats_getLatchTime(stats) };
        if latch > 0 {
            latch as u64
        } else {
            ctx.fallback_time_ns
        }
    } else {
        ctx.fallback_time_ns
    };
    (ctx.on_frame_result)(FrameResult::Committed {
        seq: ctx.seq,
        vsync_time_ns,
    });
}

pub(super) struct OnCompleteContext {
    pub(super) seq: u64,
    pub(super) fallback_time_ns: u64,
    pub(super) replaced_by_sc: HashMap<usize, ExternalLeasePin>,
    pub(super) fallback_release: Option<(usize, ReleaseFenceSlot)>,
    pub(super) on_frame_result: FrameResultFn,
}

pub(super) fn apply_transaction(
    tx: SurfaceTransaction,
    seq: u64,
    fallback_time_ns: u64,
    replaced_by_sc: HashMap<usize, ExternalLeasePin>,
    fallback_release: Option<(usize, ReleaseFenceSlot)>,
    on_frame_result: &FrameResultFn,
) {
    let ctx = Box::new(OnCompleteContext {
        seq,
        fallback_time_ns,
        replaced_by_sc,
        fallback_release,
        on_frame_result: Arc::clone(on_frame_result),
    });
    let raw_ctx = Box::into_raw(ctx).cast::<c_void>();
    // SAFETY: `raw_ctx` transfers ownership to `on_surface_tx_complete`, and optional
    // `raw_commit_ctx` transfers ownership to `on_surface_tx_commit`; SurfaceFlinger invokes
    // each registered callback exactly once per applied transaction.
    unsafe {
        asl_ndk_compat::surface_control::set_on_commit_with(
            tx.as_ptr(),
            || {
                let commit_ctx = Box::new(OnCommitContext {
                    seq,
                    fallback_time_ns,
                    on_frame_result: Arc::clone(on_frame_result),
                });
                Box::into_raw(commit_ctx).cast::<c_void>()
            },
            on_surface_tx_commit,
        );
        ASurfaceTransaction_setOnComplete(tx.as_ptr(), raw_ctx, Some(on_surface_tx_complete));
    }
    tx.apply();
}

pub(super) struct SendSurfaceControl(pub(super) NonNull<ASurfaceControl>);

// SAFETY: `ASurfaceControl_release` decrements an atomic NDK refcount and is safe to invoke on
// SurfaceFlinger's `OnComplete` callback thread once the detach transaction finishes latching.
unsafe impl Send for SendSurfaceControl {}

struct DetachCompleteContext {
    replaced_by_sc: HashMap<usize, ExternalLeasePin>,
    fallback_release: Option<(usize, ReleaseFenceSlot)>,
    controls_to_release: Vec<SendSurfaceControl>,
}

pub(super) fn apply_detach_transaction(
    tx: SurfaceTransaction,
    replaced_by_sc: HashMap<usize, ExternalLeasePin>,
    fallback_release: Option<(usize, ReleaseFenceSlot)>,
    controls_to_release: Vec<SendSurfaceControl>,
) {
    let ctx = Box::new(DetachCompleteContext {
        replaced_by_sc,
        fallback_release,
        controls_to_release,
    });
    let raw_ctx = Box::into_raw(ctx).cast::<c_void>();
    // SAFETY: `raw_ctx` transfers ownership to `on_detach_tx_complete`, which SurfaceFlinger
    // invokes once when the detach transaction latches so external leases receive their final
    // release fences and `ASurfaceControl`s remain valid across `stats` lookup.
    unsafe {
        ASurfaceTransaction_setOnComplete(tx.as_ptr(), raw_ctx, Some(on_detach_tx_complete));
    }
    tx.apply();
}

/// Callback invoked once by SurfaceFlinger when a detach `ASurfaceTransaction` completes.
///
/// # Safety
/// `context` must be a non-null pointer allocated via `Box::into_raw(Box<DetachCompleteContext>)`.
unsafe extern "C" fn on_detach_tx_complete(
    context: *mut c_void,
    stats: *mut ASurfaceTransactionStats,
) {
    if context.is_null() {
        return;
    }
    // SAFETY: `context` was allocated by `Box::into_raw` and is invoked once by SurfaceFlinger.
    let mut ctx = unsafe { Box::from_raw(context.cast::<DetachCompleteContext>()) };
    if !stats.is_null() {
        // SAFETY: `stats` is valid for the duration of this `OnComplete` callback.
        unsafe {
            harvest_previous_release_fences(stats, &mut ctx.replaced_by_sc, &ctx.fallback_release);
        }
    }
    ctx.replaced_by_sc.clear();
    for sc in ctx.controls_to_release {
        // SAFETY: Each `ASurfaceControl` was owned by `SurfaceControlPresenter` and detached above.
        unsafe { ASurfaceControl_release(sc.0.as_ptr()) };
    }
}

/// Harvests per-control `previousReleaseFenceFd` entries from `stats` into displaced external
/// leases and/or the fallback release fence slot.
///
/// # Safety
/// `stats` must be a valid non-null pointer provided to an `OnComplete` callback.
unsafe fn harvest_previous_release_fences(
    stats: *mut ASurfaceTransactionStats,
    replaced_by_sc: &mut HashMap<usize, ExternalLeasePin>,
    fallback_release: &Option<(usize, ReleaseFenceSlot)>,
) {
    let mut controls: *mut *mut ASurfaceControl = std::ptr::null_mut();
    let mut count: usize = 0;
    // SAFETY: Querying updated ASurfaceControls from `stats`.
    unsafe { ASurfaceTransactionStats_getASurfaceControls(stats, &mut controls, &mut count) };
    if !controls.is_null() && count > 0 {
        // SAFETY: `controls` contains `count` valid ASurfaceControl pointers until release.
        let slice = unsafe { std::slice::from_raw_parts(controls, count) };
        for &sc in slice {
            if sc.is_null() {
                continue;
            }
            // SAFETY: `sc` is a valid element from `getASurfaceControls`.
            let rel_fd = unsafe { ASurfaceTransactionStats_getPreviousReleaseFenceFd(stats, sc) };
            if rel_fd >= 0 {
                // SAFETY: `rel_fd` is a newly owned kernel `sync_file` FD.
                let owned = unsafe { OwnedFd::from_raw_fd(rel_fd) };
                let sc_key = sc as usize;
                if let Some(old_pin) = replaced_by_sc.remove(&sc_key) {
                    old_pin.record_release_fence(owned);
                } else if let Some((fb_sc, slot)) = fallback_release
                    && *fb_sc == sc_key
                {
                    *slot.lock_unpoison() = Some(owned);
                }
            }
        }
    }
    if !controls.is_null() {
        // SAFETY: Releasing array allocated by `getASurfaceControls`.
        unsafe { ASurfaceTransactionStats_releaseASurfaceControls(controls) };
    }
}

/// Callback invoked once by SurfaceFlinger when an applied `ASurfaceTransaction` completes.
///
/// # Safety
/// `context` must be a non-null pointer allocated via `Box::into_raw(Box<OnCompleteContext>)`.
pub(super) unsafe extern "C" fn on_surface_tx_complete(
    context: *mut c_void,
    stats: *mut ASurfaceTransactionStats,
) {
    if context.is_null() {
        return;
    }
    // SAFETY: `context` was allocated by `Box::into_raw` and is invoked once by SurfaceFlinger.
    let mut ctx = unsafe { Box::from_raw(context.cast::<OnCompleteContext>()) };

    let mut present_fence: Option<OwnedFd> = None;
    let vsync_time_ns = if !stats.is_null() {
        // SAFETY: `stats` is valid for the duration of this OnComplete callback.
        let latch = unsafe { ASurfaceTransactionStats_getLatchTime(stats) };
        // SAFETY: Caller owns the returned present fence FD when >= 0.
        let present_fd = unsafe { ASurfaceTransactionStats_getPresentFenceFd(stats) };
        if present_fd >= 0 {
            // SAFETY: Wrapping freshly owned kernel `sync_file` present fence FD.
            present_fence = Some(unsafe { OwnedFd::from_raw_fd(present_fd) });
        }

        // SAFETY: `stats` is valid for the duration of this OnComplete callback.
        unsafe {
            harvest_previous_release_fences(stats, &mut ctx.replaced_by_sc, &ctx.fallback_release);
        }
        if latch > 0 {
            latch as u64
        } else {
            ctx.fallback_time_ns
        }
    } else {
        ctx.fallback_time_ns
    };

    // Release any displaced external AHB leases whose previousReleaseFenceFd was -1 before
    // notifying KmsServer of frame completion.
    ctx.replaced_by_sc.clear();

    (ctx.on_frame_result)(FrameResult::Presented {
        seq: ctx.seq,
        vsync_time_ns,
        present_fence,
    });
}

pub(super) fn origin_rect(right: i32, bottom: i32) -> ARect {
    ARect {
        left: 0,
        top: 0,
        right,
        bottom,
    }
}

pub(super) fn clamp_source_rect(
    src_left: f32,
    src_top: f32,
    src_right: f32,
    src_bottom: f32,
    buf_w: i32,
    buf_h: i32,
) -> ARect {
    let left = (src_left.floor() as i32).clamp(0, buf_w - 1);
    let top = (src_top.floor() as i32).clamp(0, buf_h - 1);
    let right = (src_right.ceil() as i32).clamp(left + 1, buf_w);
    let bottom = (src_bottom.ceil() as i32).clamp(top + 1, buf_h);
    ARect {
        left,
        top,
        right,
        bottom,
    }
}

/// Clips a textured buffer layer to `[0..fb_w, 0..fb_h]` while proportionally cropping its
/// source rect. Returns `(src_rect, dst_rect, was_clipped)`.
pub(super) fn clip_buffer_layer_rects(
    layer: &AslComposeLayer,
    buf_w: i32,
    buf_h: i32,
    fb_w: i32,
    fb_h: i32,
) -> Option<(ARect, ARect, bool)> {
    let geom = LayerGeometry {
        dst_left: layer.dst_left,
        dst_top: layer.dst_top,
        dst_right: layer.dst_right,
        dst_bottom: layer.dst_bottom,
        src_left: layer.src_left.clamp(0.0, buf_w as f32),
        src_top: layer.src_top.clamp(0.0, buf_h as f32),
        src_right: layer.src_right.clamp(0.0, buf_w as f32),
        src_bottom: layer.src_bottom.clamp(0.0, buf_h as f32),
    };
    let clipped = clip_layer_to_bounds(geom, fb_w, fb_h)?;
    let was_clipped = clipped.dst_left != layer.dst_left
        || clipped.dst_top != layer.dst_top
        || clipped.dst_right != layer.dst_right
        || clipped.dst_bottom != layer.dst_bottom;
    let src_rect = clamp_source_rect(
        clipped.src_left,
        clipped.src_top,
        clipped.src_right,
        clipped.src_bottom,
        buf_w,
        buf_h,
    );
    let dst_rect = ARect {
        left: clipped.dst_left,
        top: clipped.dst_top,
        right: clipped.dst_right,
        bottom: clipped.dst_bottom,
    };
    Some((src_rect, dst_rect, was_clipped))
}

/// Applies buffer, geometry, z-order, alpha, transparency, dataspace, damage, and visibility onto
/// `sc`. When `layer` is `None`, submits an opaque sRGB layer at z-order 0 with full-buffer damage.
///
/// # Safety
/// `sc` must be a live `ASurfaceControl*` and `ahb` must stay alive across `tx.apply()`.
pub(super) unsafe fn apply_buffer_layer_tx(
    tx: &SurfaceTransaction,
    sc: *mut ASurfaceControl,
    ahb: &OwnedAhb,
    rects: (&ARect, &ARect),
    acquire_fence: Option<OwnedFd>,
    layer: Option<(i32, &AslComposeLayer)>,
) {
    let raw_tx = tx.as_ptr();
    let (src_rect, dst_rect) = rects;
    let acq_fd = acquire_fence.map_or(-1, IntoRawFd::into_raw_fd);
    let (z_order, alpha, opaque, dataspace, damage_rect) = match layer {
        Some((z, l)) => (
            z,
            l.alpha.clamp(0.0, 1.0),
            l.blend_mode == ASL_BLEND_NONE,
            if l.dataspace != 0 {
                l.dataspace
            } else {
                ADATASPACE_SRGB
            },
            l.damage_rect,
        ),
        None => (0, 1.0, true, ADATASPACE_SRGB, None),
    };
    let transparency = if opaque {
        ASURFACE_TRANSACTION_TRANSPARENCY_OPAQUE
    } else {
        ASURFACE_TRANSACTION_TRANSPARENCY_TRANSLUCENT
    };
    let damage_arect = damage_rect.and_then(|r| {
        let left = i32::try_from(r.x).ok()?;
        let top = i32::try_from(r.y).ok()?;
        let right = left.checked_add(i32::try_from(r.width).ok()?)?;
        let bottom = top.checked_add(i32::try_from(r.height).ok()?)?;
        (right > left && bottom > top).then_some(ARect {
            left,
            top,
            right,
            bottom,
        })
    });
    // SAFETY: Caller guarantees `sc` is live and `ahb` stays alive across `tx.apply()`;
    // `setBuffer` takes ownership of `acq_fd`.
    unsafe {
        ASurfaceTransaction_setBuffer(raw_tx, sc, ahb.as_ptr(), acq_fd);
        ASurfaceTransaction_setGeometry(raw_tx, sc, src_rect, dst_rect, 0);
        ASurfaceTransaction_setZOrder(raw_tx, sc, z_order);
        ASurfaceTransaction_setBufferAlpha(raw_tx, sc, alpha);
        ASurfaceTransaction_setBufferTransparency(raw_tx, sc, transparency);
        ASurfaceTransaction_setBufferDataSpace(raw_tx, sc, dataspace as _);
        match damage_arect {
            Some(ref dmg) => ASurfaceTransaction_setDamageRegion(raw_tx, sc, dmg, 1),
            None => ASurfaceTransaction_setDamageRegion(raw_tx, sc, std::ptr::null(), 0),
        }
        ASurfaceTransaction_setVisibility(raw_tx, sc, ASURFACE_TRANSACTION_VISIBILITY_SHOW);
    }
}
