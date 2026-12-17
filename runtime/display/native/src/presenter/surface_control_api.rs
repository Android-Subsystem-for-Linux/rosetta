//! NDK API 29 `ASurfaceControl` / `ASurfaceTransaction` bindings generated from NDK headers via
//! `bindgen`, optional API 31+ color-layer bounds helpers, and Android system property utilities.

use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
use std::sync::{Arc, OnceLock};

use crate::bridge::{ADATASPACE_SRGB, FrameResult, ROSETTA_BLEND_NONE, RosettaComposeLayer};
use crate::viewport::{LayerGeometry, clip_layer_to_bounds};

use super::FrameResultFn;
use super::ahb_2d::{ARect, OwnedAhb};
use super::egl_shader::ReleaseFenceSlot;

#[allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code
)]
mod sys {
    include!(concat!(env!("OUT_DIR"), "/surface_control_sys.rs"));
}

pub(super) use sys::{
    ASURFACE_TRANSACTION_TRANSPARENCY_OPAQUE, ASURFACE_TRANSACTION_TRANSPARENCY_TRANSLUCENT,
    ASURFACE_TRANSACTION_VISIBILITY_SHOW, ASurfaceControl, ASurfaceControl_create,
    ASurfaceControl_createFromWindow, ASurfaceControl_release, ASurfaceTransaction,
    ASurfaceTransaction_apply, ASurfaceTransaction_create, ASurfaceTransaction_delete,
    ASurfaceTransaction_reparent, ASurfaceTransaction_setBuffer,
    ASurfaceTransaction_setBufferAlpha, ASurfaceTransaction_setBufferDataSpace,
    ASurfaceTransaction_setBufferTransparency, ASurfaceTransaction_setColor,
    ASurfaceTransaction_setDamageRegion, ASurfaceTransaction_setGeometry,
    ASurfaceTransaction_setHdrMetadata_cta861_3, ASurfaceTransaction_setHdrMetadata_smpte2086,
    ASurfaceTransaction_setOnComplete, ASurfaceTransaction_setVisibility,
    ASurfaceTransaction_setZOrder, ASurfaceTransactionStats,
    ASurfaceTransactionStats_getASurfaceControls, ASurfaceTransactionStats_getLatchTime,
    ASurfaceTransactionStats_getPresentFenceFd, ASurfaceTransactionStats_getPreviousReleaseFenceFd,
    ASurfaceTransactionStats_releaseASurfaceControls,
};

/// Reads an Android system property via `libc::__system_property_get`.
pub fn read_system_property(name: &CStr) -> Option<String> {
    let mut buf = [0u8; 92];
    // SAFETY: `name` is NUL-terminated and `buf` has PROP_VALUE_MAX (92) writable bytes.
    let len = unsafe { libc::__system_property_get(name.as_ptr(), buf.as_mut_ptr().cast()) };
    if len <= 0 {
        return None;
    }
    let slice = &buf[..(len as usize).min(buf.len() - 1)];
    let s = std::str::from_utf8(slice).ok()?.trim();
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

/// Returns the running Android device's SDK API level via Bionic `android_get_device_api_level`.
pub fn device_api_level() -> i32 {
    // SAFETY: `android_get_device_api_level` is a thread-safe Bionic API 29+ libc function.
    unsafe { sys::android_get_device_api_level() }
}

/// Optional Android API 31+ helpers for crisp color-layer bounds and root clipping.
pub(super) struct Api31ColorBounds {
    pub(super) tx_set_position:
        unsafe extern "C" fn(*mut ASurfaceTransaction, *mut ASurfaceControl, i32, i32),
    pub(super) tx_set_crop:
        unsafe extern "C" fn(*mut ASurfaceTransaction, *mut ASurfaceControl, *const ARect),
}

// SAFETY: Immutable process-lifetime function pointers resolved from `libandroid.so`.
unsafe impl Send for Api31ColorBounds {}
// SAFETY: Function pointers are immutable after `OnceLock` initialization.
unsafe impl Sync for Api31ColorBounds {}

pub(super) type OnCommitCallback = unsafe extern "C" fn(*mut c_void, *mut ASurfaceTransactionStats);
pub(super) type SetOnCommitFn =
    unsafe extern "C" fn(*mut ASurfaceTransaction, *mut c_void, Option<OnCommitCallback>);

pub(crate) fn libandroid_handle() -> *mut c_void {
    static HANDLE: OnceLock<usize> = OnceLock::new();
    *HANDLE.get_or_init(|| {
        // SAFETY: Opening system `libandroid.so` for process lifetime if not globally visible.
        let lib =
            unsafe { libc::dlopen(c"libandroid.so".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if lib.is_null() {
            libc::RTLD_DEFAULT as usize
        } else {
            lib as usize
        }
    }) as *mut c_void
}

pub(super) fn api31_color_bounds() -> Option<&'static Api31ColorBounds> {
    static API31: OnceLock<Option<Api31ColorBounds>> = OnceLock::new();
    API31
        .get_or_init(|| {
            let handle = libandroid_handle();
            Some(Api31ColorBounds {
                tx_set_position: load_sym(handle, c"ASurfaceTransaction_setPosition")?,
                tx_set_crop: load_sym(handle, c"ASurfaceTransaction_setCrop")?,
            })
        })
        .as_ref()
}

pub(super) fn api31_on_commit() -> Option<SetOnCommitFn> {
    static ON_COMMIT: OnceLock<Option<SetOnCommitFn>> = OnceLock::new();
    *ON_COMMIT.get_or_init(|| load_sym(libandroid_handle(), c"ASurfaceTransaction_setOnCommit"))
}

const ANATIVEWINDOW_FRAME_RATE_COMPATIBILITY_DEFAULT: i8 = 0;
const ANATIVEWINDOW_CHANGE_FRAME_RATE_ONLY_IF_SEAMLESS: i8 = 0;

#[derive(Clone, Copy)]
enum FrameRateApi {
    Api31(unsafe extern "C" fn(*mut ASurfaceTransaction, *mut ASurfaceControl, f32, i8, i8)),
    Api30(unsafe extern "C" fn(*mut ASurfaceTransaction, *mut ASurfaceControl, f32, i8)),
}

fn frame_rate_api() -> Option<FrameRateApi> {
    static API: OnceLock<Option<FrameRateApi>> = OnceLock::new();
    *API.get_or_init(|| {
        let handle = libandroid_handle();
        if let Some(f) = load_sym(
            handle,
            c"ASurfaceTransaction_setFrameRateWithChangeStrategy",
        ) {
            return Some(FrameRateApi::Api31(f));
        }
        load_sym(handle, c"ASurfaceTransaction_setFrameRate").map(FrameRateApi::Api30)
    })
}

/// Applies an optional API 30+/31+ SurfaceFlinger frame-rate vote onto `sc`.
///
/// # Safety
/// `tx` and `sc` must be live pointers.
pub(super) unsafe fn apply_surface_frame_rate(
    tx: *mut ASurfaceTransaction,
    sc: *mut ASurfaceControl,
    frame_rate_hz: f32,
) {
    match frame_rate_api() {
        Some(FrameRateApi::Api31(f)) => {
            // SAFETY: `tx` and `sc` are valid live pointers.
            unsafe {
                f(
                    tx,
                    sc,
                    frame_rate_hz,
                    ANATIVEWINDOW_FRAME_RATE_COMPATIBILITY_DEFAULT,
                    ANATIVEWINDOW_CHANGE_FRAME_RATE_ONLY_IF_SEAMLESS,
                );
            }
        }
        Some(FrameRateApi::Api30(f)) => {
            // SAFETY: `tx` and `sc` are valid live pointers.
            unsafe {
                f(
                    tx,
                    sc,
                    frame_rate_hz,
                    ANATIVEWINDOW_FRAME_RATE_COMPATIBILITY_DEFAULT,
                );
            }
        }
        None => {}
    }
}

pub(crate) fn load_sym<T: Copy>(handle: *mut c_void, name: &CStr) -> Option<T> {
    // SAFETY: `handle` is `RTLD_DEFAULT` or a valid `dlopen` handle, and `name` is NUL-terminated.
    let ptr = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if ptr.is_null() {
        None
    } else {
        // SAFETY: Caller guarantees `T` matches the exact C ABI signature of `name` in `surface_control.h`.
        Some(unsafe { std::mem::transmute_copy(&ptr) })
    }
}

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
    pub(super) replaced_by_sc: HashMap<usize, u32>,
    pub(super) extra_release_fences: HashMap<u32, OwnedFd>,
    pub(super) fallback_release: Option<(usize, ReleaseFenceSlot)>,
    pub(super) on_frame_result: FrameResultFn,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_transaction(
    tx: *mut ASurfaceTransaction,
    seq: u64,
    fallback_time_ns: u64,
    replaced_by_sc: HashMap<usize, u32>,
    extra_release_fences: HashMap<u32, OwnedFd>,
    fallback_release: Option<(usize, ReleaseFenceSlot)>,
    on_frame_result: &FrameResultFn,
) {
    let ctx = Box::new(OnCompleteContext {
        seq,
        fallback_time_ns,
        replaced_by_sc,
        extra_release_fences,
        fallback_release,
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

    let mut release_fences = std::mem::take(&mut ctx.extra_release_fences);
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
                let rel_fd =
                    unsafe { ASurfaceTransactionStats_getPreviousReleaseFenceFd(stats, sc) };
                if rel_fd >= 0 {
                    // SAFETY: `rel_fd` is a newly owned kernel `sync_file` FD.
                    let owned = unsafe { OwnedFd::from_raw_fd(rel_fd) };
                    let sc_key = sc as usize;
                    if let Some(old_cb) = ctx.replaced_by_sc.remove(&sc_key) {
                        release_fences.insert(old_cb, owned);
                    } else if let Some((fb_sc, ref slot)) = ctx.fallback_release
                        && fb_sc == sc_key
                    {
                        *slot
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(owned);
                    }
                }
            }
        }
        if !controls.is_null() {
            // SAFETY: Releasing array allocated by `getASurfaceControls`.
            unsafe { ASurfaceTransactionStats_releaseASurfaceControls(controls) };
        }
        if latch > 0 {
            latch as u64
        } else {
            ctx.fallback_time_ns
        }
    } else {
        ctx.fallback_time_ns
    };

    (ctx.on_frame_result)(FrameResult::Presented {
        seq: ctx.seq,
        vsync_time_ns,
        present_fence,
        release_fences,
    });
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
/// source rect across all 8 transforms. Returns `(src_rect, dst_rect, was_clipped)`.
pub(super) fn clip_buffer_layer_rects(
    layer: &RosettaComposeLayer,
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
        transform: layer.transform,
        is_textured: true,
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

pub(super) fn clip_color_layer_bounds(
    layer: &mut RosettaComposeLayer,
    fb_w: i32,
    fb_h: i32,
) -> bool {
    let geom = LayerGeometry {
        dst_left: layer.dst_left,
        dst_top: layer.dst_top,
        dst_right: layer.dst_right,
        dst_bottom: layer.dst_bottom,
        src_left: 0.0,
        src_top: 0.0,
        src_right: 0.0,
        src_bottom: 0.0,
        transform: layer.transform,
        is_textured: false,
    };
    let Some(clipped) = clip_layer_to_bounds(geom, fb_w, fb_h) else {
        return false;
    };
    layer.dst_left = clipped.dst_left;
    layer.dst_top = clipped.dst_top;
    layer.dst_right = clipped.dst_right;
    layer.dst_bottom = clipped.dst_bottom;
    true
}

/// Applies buffer, geometry, z-order, alpha, transparency, dataspace, and visibility onto `sc`.
///
/// # Safety
/// `tx` and `sc` must be live pointers; `ahb` must stay alive across `ASurfaceTransaction_apply`.
pub(super) unsafe fn apply_buffer_layer_tx(
    tx: *mut ASurfaceTransaction,
    sc: *mut ASurfaceControl,
    ahb: &OwnedAhb,
    rects: (&ARect, &ARect),
    z_order: i32,
    layer: RosettaComposeLayer,
) {
    let (src_rect, dst_rect) = rects;
    let acq_fd = layer.acquire_fence.map_or(-1, IntoRawFd::into_raw_fd);
    let transparency = if layer.blend_mode == ROSETTA_BLEND_NONE {
        ASURFACE_TRANSACTION_TRANSPARENCY_OPAQUE
    } else {
        ASURFACE_TRANSACTION_TRANSPARENCY_TRANSLUCENT
    };
    let dataspace = if layer.dataspace != 0 {
        layer.dataspace
    } else {
        ADATASPACE_SRGB
    };
    let damage_arect = layer.damage_rect.and_then(|r| {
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
    let smpte_ptr = layer
        .hdr_metadata
        .smpte2086
        .as_ref()
        .map_or(std::ptr::null_mut(), |m| {
            std::ptr::from_ref(m).cast_mut().cast()
        });
    let cta_ptr = layer
        .hdr_metadata
        .cta861_3
        .as_ref()
        .map_or(std::ptr::null_mut(), |m| {
            std::ptr::from_ref(m).cast_mut().cast()
        });
    // SAFETY: Caller guarantees `tx`, `sc`, and `ahb` are valid; `setBuffer` takes ownership of `acq_fd`.
    unsafe {
        ASurfaceTransaction_setBuffer(tx, sc, ahb.as_ndk_ptr(), acq_fd);
        ASurfaceTransaction_setGeometry(tx, sc, src_rect, dst_rect, layer.transform as i32);
        ASurfaceTransaction_setZOrder(tx, sc, z_order);
        ASurfaceTransaction_setBufferAlpha(tx, sc, layer.alpha.clamp(0.0, 1.0));
        ASurfaceTransaction_setBufferTransparency(tx, sc, transparency);
        ASurfaceTransaction_setBufferDataSpace(tx, sc, dataspace as _);
        match damage_arect {
            Some(ref dmg) => ASurfaceTransaction_setDamageRegion(tx, sc, dmg, 1),
            None => ASurfaceTransaction_setDamageRegion(tx, sc, std::ptr::null(), 0),
        }
        ASurfaceTransaction_setHdrMetadata_smpte2086(tx, sc, smpte_ptr);
        ASurfaceTransaction_setHdrMetadata_cta861_3(tx, sc, cta_ptr);
        ASurfaceTransaction_setVisibility(tx, sc, ASURFACE_TRANSACTION_VISIBILITY_SHOW);
    }
}

/// Applies solid-color fill, optional API 31+ bounds, z-order, and visibility onto `sc`.
///
/// # Safety
/// `tx` and `sc` must be live pointers.
pub(super) unsafe fn apply_color_layer_tx(
    tx: *mut ASurfaceTransaction,
    sc: *mut ASurfaceControl,
    z_order: i32,
    layer: &RosettaComposeLayer,
) {
    let a_norm = (f32::from(layer.color_a) / 255.0) * layer.alpha.clamp(0.0, 1.0);
    let (r, g, b) = if layer.color_a > 0 {
        let a_src = f32::from(layer.color_a);
        (
            (f32::from(layer.color_r) / a_src).clamp(0.0, 1.0),
            (f32::from(layer.color_g) / a_src).clamp(0.0, 1.0),
            (f32::from(layer.color_b) / a_src).clamp(0.0, 1.0),
        )
    } else {
        (0.0, 0.0, 0.0)
    };
    // SAFETY: Caller guarantees `tx` and `sc` are live.
    unsafe {
        ASurfaceTransaction_setColor(tx, sc, r, g, b, a_norm, ADATASPACE_SRGB as _);
        if let Some(bounds) = api31_color_bounds() {
            let crop = ARect {
                left: 0,
                top: 0,
                right: (layer.dst_right - layer.dst_left).max(1),
                bottom: (layer.dst_bottom - layer.dst_top).max(1),
            };
            (bounds.tx_set_position)(tx, sc, layer.dst_left, layer.dst_top);
            (bounds.tx_set_crop)(tx, sc, &crop);
        }
        ASurfaceTransaction_setZOrder(tx, sc, z_order);
        ASurfaceTransaction_setVisibility(tx, sc, ASURFACE_TRANSACTION_VISIBILITY_SHOW);
    }
}
