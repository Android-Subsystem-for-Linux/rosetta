//! Runtime `dlsym` loader for Android NDK `ASurfaceControl` / `ASurfaceTransaction` (API 29+)
//! and Android system property helpers (API 26-clean, zero hard symbols above API 26).

use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
use std::sync::OnceLock;

use crate::bridge::{ADATASPACE_SRGB, FrameResult, ROSETTA_BLEND_NONE, RosettaComposeLayer};

use super::FrameResultFn;
use super::ahb_2d::{ARect, OwnedAhb};

pub type ASurfaceControl = c_void;
pub type ASurfaceTransaction = c_void;
pub type ASurfaceTransactionStats = c_void;

pub const ASURFACE_TRANSACTION_VISIBILITY_HIDE: i8 = 0;
pub const ASURFACE_TRANSACTION_VISIBILITY_SHOW: i8 = 1;

pub const ASURFACE_TRANSACTION_TRANSPARENCY_TRANSLUCENT: i8 = 1;
pub const ASURFACE_TRANSACTION_TRANSPARENCY_OPAQUE: i8 = 2;

pub type OnCompleteFn =
    unsafe extern "C" fn(context: *mut c_void, stats: *mut ASurfaceTransactionStats);

unsafe extern "C" {
    fn __system_property_get(name: *const c_char, value: *mut c_char) -> c_int;
}

/// Reads an Android system property via libc `__system_property_get` (available since API 1).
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

/// Returns the running Android device's SDK API level (`ro.build.version.sdk`), matching
/// AOSP's inline `android_get_device_api_level()` without requiring API 29 libc symbols.
pub fn device_api_level() -> i32 {
    static API_LEVEL: OnceLock<i32> = OnceLock::new();
    *API_LEVEL.get_or_init(|| {
        read_system_property(c"ro.build.version.sdk")
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(26)
    })
}

pub struct SurfaceControlApi {
    pub create_from_window:
        unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut ASurfaceControl,
    pub create: unsafe extern "C" fn(*mut ASurfaceControl, *const c_char) -> *mut ASurfaceControl,
    pub release: unsafe extern "C" fn(*mut ASurfaceControl),
    pub tx_create: unsafe extern "C" fn() -> *mut ASurfaceTransaction,
    pub tx_delete: unsafe extern "C" fn(*mut ASurfaceTransaction),
    pub tx_apply: unsafe extern "C" fn(*mut ASurfaceTransaction),
    pub tx_set_on_complete:
        unsafe extern "C" fn(*mut ASurfaceTransaction, *mut c_void, OnCompleteFn),
    pub tx_reparent:
        unsafe extern "C" fn(*mut ASurfaceTransaction, *mut ASurfaceControl, *mut ASurfaceControl),
    pub tx_set_visibility: unsafe extern "C" fn(*mut ASurfaceTransaction, *mut ASurfaceControl, i8),
    pub tx_set_z_order: unsafe extern "C" fn(*mut ASurfaceTransaction, *mut ASurfaceControl, i32),
    pub tx_set_buffer:
        unsafe extern "C" fn(*mut ASurfaceTransaction, *mut ASurfaceControl, *mut c_void, c_int),
    pub tx_set_color: unsafe extern "C" fn(
        *mut ASurfaceTransaction,
        *mut ASurfaceControl,
        f32,
        f32,
        f32,
        f32,
        i32,
    ),
    pub tx_set_geometry: unsafe extern "C" fn(
        *mut ASurfaceTransaction,
        *mut ASurfaceControl,
        *const ARect,
        *const ARect,
        i32,
    ),
    pub tx_set_buffer_transparency:
        unsafe extern "C" fn(*mut ASurfaceTransaction, *mut ASurfaceControl, i8),
    pub tx_set_buffer_alpha:
        unsafe extern "C" fn(*mut ASurfaceTransaction, *mut ASurfaceControl, f32),
    pub tx_set_buffer_data_space:
        unsafe extern "C" fn(*mut ASurfaceTransaction, *mut ASurfaceControl, i32),
    pub stats_get_latch_time: unsafe extern "C" fn(*mut ASurfaceTransactionStats) -> i64,
    pub stats_get_present_fence_fd: unsafe extern "C" fn(*mut ASurfaceTransactionStats) -> c_int,
    pub stats_get_controls: unsafe extern "C" fn(
        *mut ASurfaceTransactionStats,
        *mut *mut *mut ASurfaceControl,
        *mut usize,
    ),
    pub stats_release_controls: unsafe extern "C" fn(*mut *mut ASurfaceControl),
    pub stats_get_previous_release_fence_fd:
        unsafe extern "C" fn(*mut ASurfaceTransactionStats, *mut ASurfaceControl) -> c_int,
    // Optional API 31+ helpers for crisp color-layer bounds and root clipping.
    pub tx_set_position:
        Option<unsafe extern "C" fn(*mut ASurfaceTransaction, *mut ASurfaceControl, i32, i32)>,
    pub tx_set_crop:
        Option<unsafe extern "C" fn(*mut ASurfaceTransaction, *mut ASurfaceControl, *const ARect)>,
}

// SAFETY: `SurfaceControlApi` holds immutable process-lifetime function pointers from `libandroid.so`.
unsafe impl Send for SurfaceControlApi {}
// SAFETY: Function pointers are immutable after `OnceLock` initialization.
unsafe impl Sync for SurfaceControlApi {}

impl SurfaceControlApi {
    pub fn load() -> Option<&'static Self> {
        static API: OnceLock<Option<SurfaceControlApi>> = OnceLock::new();
        API.get_or_init(Self::load_inner).as_ref()
    }

    pub fn has_api31_color_bounds(&self) -> bool {
        self.tx_set_position.is_some() && self.tx_set_crop.is_some()
    }

    fn load_inner() -> Option<Self> {
        if device_api_level() < super::SURFACE_CONTROL_MIN_API {
            return None;
        }
        // `libandroid.so` is already linked into our process; resolve via RTLD_DEFAULT (fallback dlopen).
        // SAFETY: Opening system `libandroid.so` for process lifetime if not already globally visible.
        let lib =
            unsafe { libc::dlopen(c"libandroid.so".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        let handle = if lib.is_null() {
            libc::RTLD_DEFAULT
        } else {
            lib
        };

        Some(Self {
            create_from_window: load_sym(handle, c"ASurfaceControl_createFromWindow")?,
            create: load_sym(handle, c"ASurfaceControl_create")?,
            release: load_sym(handle, c"ASurfaceControl_release")?,
            tx_create: load_sym(handle, c"ASurfaceTransaction_create")?,
            tx_delete: load_sym(handle, c"ASurfaceTransaction_delete")?,
            tx_apply: load_sym(handle, c"ASurfaceTransaction_apply")?,
            tx_set_on_complete: load_sym(handle, c"ASurfaceTransaction_setOnComplete")?,
            tx_reparent: load_sym(handle, c"ASurfaceTransaction_reparent")?,
            tx_set_visibility: load_sym(handle, c"ASurfaceTransaction_setVisibility")?,
            tx_set_z_order: load_sym(handle, c"ASurfaceTransaction_setZOrder")?,
            tx_set_buffer: load_sym(handle, c"ASurfaceTransaction_setBuffer")?,
            tx_set_color: load_sym(handle, c"ASurfaceTransaction_setColor")?,
            tx_set_geometry: load_sym(handle, c"ASurfaceTransaction_setGeometry")?,
            tx_set_buffer_transparency: load_sym(
                handle,
                c"ASurfaceTransaction_setBufferTransparency",
            )?,
            tx_set_buffer_alpha: load_sym(handle, c"ASurfaceTransaction_setBufferAlpha")?,
            tx_set_buffer_data_space: load_sym(handle, c"ASurfaceTransaction_setBufferDataSpace")?,
            stats_get_latch_time: load_sym(handle, c"ASurfaceTransactionStats_getLatchTime")?,
            stats_get_present_fence_fd: load_sym(
                handle,
                c"ASurfaceTransactionStats_getPresentFenceFd",
            )?,
            stats_get_controls: load_sym(handle, c"ASurfaceTransactionStats_getASurfaceControls")?,
            stats_release_controls: load_sym(
                handle,
                c"ASurfaceTransactionStats_releaseASurfaceControls",
            )?,
            stats_get_previous_release_fence_fd: load_sym(
                handle,
                c"ASurfaceTransactionStats_getPreviousReleaseFenceFd",
            )?,
            tx_set_position: load_sym(handle, c"ASurfaceTransaction_setPosition"),
            tx_set_crop: load_sym(handle, c"ASurfaceTransaction_setCrop"),
        })
    }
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

pub struct OnCompleteContext {
    pub api: &'static SurfaceControlApi,
    pub seq: u64,
    pub fallback_time_ns: u64,
    pub replaced_by_sc: HashMap<usize, u32>,
    pub extra_release_fences: HashMap<u32, OwnedFd>,
    pub on_frame_result: FrameResultFn,
}

/// Callback invoked once by SurfaceFlinger when an applied `ASurfaceTransaction` completes.
///
/// # Safety
/// `context` must be a non-null pointer allocated via `Box::into_raw(Box<OnCompleteContext>)`.
pub unsafe extern "C" fn on_surface_tx_complete(
    context: *mut c_void,
    stats: *mut ASurfaceTransactionStats,
) {
    if context.is_null() {
        return;
    }
    // SAFETY: `context` was allocated by `Box::into_raw` and is invoked once by SurfaceFlinger.
    let mut ctx = unsafe { Box::from_raw(context.cast::<OnCompleteContext>()) };
    let api = ctx.api;

    let mut release_fences = std::mem::take(&mut ctx.extra_release_fences);
    let vsync_time_ns = if !stats.is_null() {
        // SAFETY: `stats` is valid for the duration of this OnComplete callback.
        let latch = unsafe { (api.stats_get_latch_time)(stats) };
        // SAFETY: Caller owns the returned present fence FD when >= 0.
        let present_fd = unsafe { (api.stats_get_present_fence_fd)(stats) };
        if present_fd >= 0 {
            // SAFETY: Closing freshly owned present fence FD.
            unsafe { libc::close(present_fd) };
        }

        let mut controls: *mut *mut ASurfaceControl = std::ptr::null_mut();
        let mut count: usize = 0;
        // SAFETY: Querying updated ASurfaceControls from `stats`.
        unsafe { (api.stats_get_controls)(stats, &mut controls, &mut count) };
        if !controls.is_null() && count > 0 {
            // SAFETY: `controls` contains `count` valid ASurfaceControl pointers until release.
            let slice = unsafe { std::slice::from_raw_parts(controls, count) };
            for &sc in slice {
                if sc.is_null() {
                    continue;
                }
                // SAFETY: `sc` is a valid element from `stats_get_controls`.
                let rel_fd = unsafe { (api.stats_get_previous_release_fence_fd)(stats, sc) };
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
            // SAFETY: Releasing array allocated by `stats_get_controls`.
            unsafe { (api.stats_release_controls)(controls) };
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

pub fn clamp_source_rect(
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

/// Applies buffer, geometry, z-order, alpha, transparency, dataspace, and visibility onto `sc`.
///
/// # Safety
/// `tx` and `sc` must be live pointers created from `api`; `ahb` must stay alive across `tx_apply`.
pub unsafe fn apply_buffer_layer_tx(
    api: &SurfaceControlApi,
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
    // SAFETY: Caller guarantees `tx`, `sc`, and `ahb` are valid; `tx_set_buffer` takes ownership of `acq_fd`.
    unsafe {
        (api.tx_set_buffer)(tx, sc, ahb.as_ptr(), acq_fd);
        (api.tx_set_geometry)(tx, sc, src_rect, dst_rect, layer.transform as i32);
        (api.tx_set_z_order)(tx, sc, z_order);
        (api.tx_set_buffer_alpha)(tx, sc, layer.alpha.clamp(0.0, 1.0));
        (api.tx_set_buffer_transparency)(tx, sc, transparency);
        (api.tx_set_buffer_data_space)(tx, sc, dataspace);
        (api.tx_set_visibility)(tx, sc, ASURFACE_TRANSACTION_VISIBILITY_SHOW);
    }
}

/// Applies solid-color fill, optional API 31+ bounds, z-order, and visibility onto `sc`.
///
/// # Safety
/// `tx` and `sc` must be live pointers created from `api`.
pub unsafe fn apply_color_layer_tx(
    api: &SurfaceControlApi,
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
        (api.tx_set_color)(tx, sc, r, g, b, a_norm, ADATASPACE_SRGB);
        if let (Some(set_pos), Some(set_crop)) = (api.tx_set_position, api.tx_set_crop) {
            let crop = ARect {
                left: 0,
                top: 0,
                right: (layer.dst_right - layer.dst_left).max(1),
                bottom: (layer.dst_bottom - layer.dst_top).max(1),
            };
            set_pos(tx, sc, layer.dst_left, layer.dst_top);
            set_crop(tx, sc, &crop);
        }
        (api.tx_set_z_order)(tx, sc, z_order);
        (api.tx_set_visibility)(tx, sc, ASURFACE_TRANSACTION_VISIBILITY_SHOW);
    }
}
