//! Direct NDK API 29 `ASurfaceControl` / `ASurfaceTransaction` bindings, optional API 31+
//! color-layer bounds helpers, and Android system property utilities.

use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
use std::sync::OnceLock;

use crate::bridge::{
    ADATASPACE_SRGB, FrameResult, HdrMetadataCta8613, HdrMetadataSmpte2086, ROSETTA_BLEND_NONE,
    RosettaComposeLayer,
};
use crate::viewport::{LayerGeometry, clip_layer_to_bounds};

use super::FrameResultFn;
use super::ahb_2d::{ARect, OwnedAhb};

pub type ASurfaceControl = c_void;
pub type ASurfaceTransaction = c_void;
pub type ASurfaceTransactionStats = c_void;

pub const ASURFACE_TRANSACTION_VISIBILITY_SHOW: i8 = 1;

pub const ASURFACE_TRANSACTION_TRANSPARENCY_TRANSLUCENT: i8 = 1;
pub const ASURFACE_TRANSACTION_TRANSPARENCY_OPAQUE: i8 = 2;

pub type OnCompleteFn =
    unsafe extern "C" fn(context: *mut c_void, stats: *mut ASurfaceTransactionStats);

unsafe extern "C" {
    fn __system_property_get(name: *const c_char, value: *mut c_char) -> c_int;
    fn android_get_device_api_level() -> c_int;

    pub(super) fn ASurfaceControl_createFromWindow(
        window: *mut c_void,
        debug_name: *const c_char,
    ) -> *mut ASurfaceControl;
    pub(super) fn ASurfaceControl_create(
        parent: *mut ASurfaceControl,
        debug_name: *const c_char,
    ) -> *mut ASurfaceControl;
    pub(super) fn ASurfaceControl_release(surface_control: *mut ASurfaceControl);

    pub(super) fn ASurfaceTransaction_create() -> *mut ASurfaceTransaction;
    pub(super) fn ASurfaceTransaction_delete(transaction: *mut ASurfaceTransaction);
    pub(super) fn ASurfaceTransaction_apply(transaction: *mut ASurfaceTransaction);
    pub(super) fn ASurfaceTransaction_setOnComplete(
        transaction: *mut ASurfaceTransaction,
        context: *mut c_void,
        func: OnCompleteFn,
    );
    pub(super) fn ASurfaceTransaction_reparent(
        transaction: *mut ASurfaceTransaction,
        surface_control: *mut ASurfaceControl,
        new_parent: *mut ASurfaceControl,
    );
    pub(super) fn ASurfaceTransaction_setVisibility(
        transaction: *mut ASurfaceTransaction,
        surface_control: *mut ASurfaceControl,
        visibility: i8,
    );
    pub(super) fn ASurfaceTransaction_setZOrder(
        transaction: *mut ASurfaceTransaction,
        surface_control: *mut ASurfaceControl,
        z_order: i32,
    );
    pub(super) fn ASurfaceTransaction_setBuffer(
        transaction: *mut ASurfaceTransaction,
        surface_control: *mut ASurfaceControl,
        buffer: *mut c_void,
        acquire_fence_fd: c_int,
    );
    pub(super) fn ASurfaceTransaction_setColor(
        transaction: *mut ASurfaceTransaction,
        surface_control: *mut ASurfaceControl,
        r: f32,
        g: f32,
        b: f32,
        alpha: f32,
        dataspace: i32,
    );
    pub(super) fn ASurfaceTransaction_setGeometry(
        transaction: *mut ASurfaceTransaction,
        surface_control: *mut ASurfaceControl,
        source: *const ARect,
        destination: *const ARect,
        transform: i32,
    );
    pub(super) fn ASurfaceTransaction_setBufferTransparency(
        transaction: *mut ASurfaceTransaction,
        surface_control: *mut ASurfaceControl,
        transparency: i8,
    );
    pub(super) fn ASurfaceTransaction_setBufferAlpha(
        transaction: *mut ASurfaceTransaction,
        surface_control: *mut ASurfaceControl,
        alpha: f32,
    );
    pub(super) fn ASurfaceTransaction_setBufferDataSpace(
        transaction: *mut ASurfaceTransaction,
        surface_control: *mut ASurfaceControl,
        dataspace: i32,
    );
    pub(super) fn ASurfaceTransaction_setDamageRegion(
        transaction: *mut ASurfaceTransaction,
        surface_control: *mut ASurfaceControl,
        rects: *const ARect,
        count: u32,
    );
    pub(super) fn ASurfaceTransaction_setHdrMetadata_smpte2086(
        transaction: *mut ASurfaceTransaction,
        surface_control: *mut ASurfaceControl,
        metadata: *const HdrMetadataSmpte2086,
    );
    pub(super) fn ASurfaceTransaction_setHdrMetadata_cta861_3(
        transaction: *mut ASurfaceTransaction,
        surface_control: *mut ASurfaceControl,
        metadata: *const HdrMetadataCta8613,
    );

    pub(super) fn ASurfaceTransactionStats_getLatchTime(
        stats: *mut ASurfaceTransactionStats,
    ) -> i64;
    pub(super) fn ASurfaceTransactionStats_getPresentFenceFd(
        stats: *mut ASurfaceTransactionStats,
    ) -> c_int;
    pub(super) fn ASurfaceTransactionStats_getASurfaceControls(
        stats: *mut ASurfaceTransactionStats,
        out_controls: *mut *mut *mut ASurfaceControl,
        out_size: *mut usize,
    );
    pub(super) fn ASurfaceTransactionStats_releaseASurfaceControls(
        controls: *mut *mut ASurfaceControl,
    );
    pub(super) fn ASurfaceTransactionStats_getPreviousReleaseFenceFd(
        stats: *mut ASurfaceTransactionStats,
        surface_control: *mut ASurfaceControl,
    ) -> c_int;
}

/// Reads an Android system property via libc `__system_property_get`.
pub fn read_system_property(name: &CStr) -> Option<String> {
    let mut buf = [0u8; 92];
    // SAFETY: `name` is NUL-terminated and `buf` has PROP_VALUE_MAX (92) writable bytes.
    let len = unsafe { __system_property_get(name.as_ptr(), buf.as_mut_ptr().cast()) };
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
    unsafe { android_get_device_api_level() }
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

pub(super) fn api31_color_bounds() -> Option<&'static Api31ColorBounds> {
    static API31: OnceLock<Option<Api31ColorBounds>> = OnceLock::new();
    API31
        .get_or_init(|| {
            // SAFETY: Opening system `libandroid.so` for process lifetime if not globally visible.
            let lib = unsafe {
                libc::dlopen(c"libandroid.so".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL)
            };
            let handle = if lib.is_null() {
                libc::RTLD_DEFAULT
            } else {
                lib
            };
            Some(Api31ColorBounds {
                tx_set_position: load_sym(handle, c"ASurfaceTransaction_setPosition")?,
                tx_set_crop: load_sym(handle, c"ASurfaceTransaction_setCrop")?,
            })
        })
        .as_ref()
}

fn load_sym<T: Copy>(handle: *mut c_void, name: &CStr) -> Option<T> {
    // SAFETY: `handle` is `RTLD_DEFAULT` or a valid `dlopen` handle, and `name` is NUL-terminated.
    let ptr = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if ptr.is_null() {
        None
    } else {
        // SAFETY: Caller guarantees `T` matches the exact C ABI signature of `name` in `surface_control.h`.
        Some(unsafe { std::mem::transmute_copy(&ptr) })
    }
}

pub(super) struct OnCompleteContext {
    pub(super) seq: u64,
    pub(super) fallback_time_ns: u64,
    pub(super) replaced_by_sc: HashMap<usize, u32>,
    pub(super) extra_release_fences: HashMap<u32, OwnedFd>,
    pub(super) on_frame_result: FrameResultFn,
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
    let vsync_time_ns = if !stats.is_null() {
        // SAFETY: `stats` is valid for the duration of this OnComplete callback.
        let latch = unsafe { ASurfaceTransactionStats_getLatchTime(stats) };
        // SAFETY: Caller owns the returned present fence FD when >= 0.
        let present_fd = unsafe { ASurfaceTransactionStats_getPresentFenceFd(stats) };
        if present_fd >= 0 {
            // SAFETY: Closing freshly owned present fence FD.
            unsafe { libc::close(present_fd) };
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
                    if let Some(old_cb) = ctx.replaced_by_sc.remove(&(sc as usize)) {
                        release_fences.insert(old_cb, owned);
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
    let acq_fd = layer
        .acquire_fence
        .map(IntoRawFd::into_raw_fd)
        .unwrap_or(-1);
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
        .map_or(std::ptr::null(), std::ptr::from_ref);
    let cta_ptr = layer
        .hdr_metadata
        .cta861_3
        .as_ref()
        .map_or(std::ptr::null(), std::ptr::from_ref);
    // SAFETY: Caller guarantees `tx`, `sc`, and `ahb` are valid; `setBuffer` takes ownership of `acq_fd`.
    unsafe {
        ASurfaceTransaction_setBuffer(tx, sc, ahb.as_ptr(), acq_fd);
        ASurfaceTransaction_setGeometry(tx, sc, src_rect, dst_rect, layer.transform as i32);
        ASurfaceTransaction_setZOrder(tx, sc, z_order);
        ASurfaceTransaction_setBufferAlpha(tx, sc, layer.alpha.clamp(0.0, 1.0));
        ASurfaceTransaction_setBufferTransparency(tx, sc, transparency);
        ASurfaceTransaction_setBufferDataSpace(tx, sc, dataspace);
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
        ASurfaceTransaction_setColor(tx, sc, r, g, b, a_norm, ADATASPACE_SRGB);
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
