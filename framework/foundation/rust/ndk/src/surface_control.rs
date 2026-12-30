//! Android `ASurfaceControl` / `ASurfaceTransaction` API 29 bindings (generated from NDK
//! `<android/surface_control.h>` via `bindgen`) and optional API 30/31+ extensions resolved
//! dynamically from `libandroid.so` via `libloading`.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::OnceLock;

use crate::dl::{libandroid, load_bindgen_fn};

#[allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code,
    reason = "bindgen output from NDK <android/surface_control.h>"
)]
pub mod sys {
    include!(concat!(env!("OUT_DIR"), "/surface_control_sys.rs"));
}

#[allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code,
    reason = "bindgen API 31+ typedef output from NDK <android/surface_control.h>"
)]
mod ext {
    include!(concat!(env!("OUT_DIR"), "/surface_control_ext_sys.rs"));
}

/// NDK `ARect` (`<android/rect.h>`), re-exported from `ndk_sys`.
pub use ndk_sys::ARect as Rect;

/// Callback signature for API 31+ `ASurfaceTransaction_setOnCommit`.
pub type OnCommitCallback =
    unsafe extern "C" fn(context: *mut c_void, stats: *mut sys::ASurfaceTransactionStats);

/// RAII owner for an Android `ASurfaceTransaction*`, deleting it automatically on drop.
#[derive(Debug)]
pub struct SurfaceTransaction(NonNull<sys::ASurfaceTransaction>);

impl SurfaceTransaction {
    /// Allocates a new `ASurfaceTransaction`, returning `None` if creation fails.
    pub fn new() -> Option<Self> {
        // SAFETY: `ASurfaceTransaction_create` returns an owned `ASurfaceTransaction*` or null.
        NonNull::new(unsafe { sys::ASurfaceTransaction_create() }).map(Self)
    }

    pub fn as_ptr(&self) -> *mut sys::ASurfaceTransaction {
        self.0.as_ptr()
    }

    /// Applies this transaction and consumes it so `Drop` immediately deletes the handle.
    pub fn apply(self) {
        // SAFETY: `self.0` is a live owned `ASurfaceTransaction*`; `Drop` deletes it on return.
        unsafe { sys::ASurfaceTransaction_apply(self.0.as_ptr()) };
    }
}

impl Drop for SurfaceTransaction {
    fn drop(&mut self) {
        // SAFETY: `self.0` is uniquely owned by `self` and deleted once here.
        unsafe { sys::ASurfaceTransaction_delete(self.0.as_ptr()) };
    }
}

fn api31_set_crop() -> ext::AslSetCropFn {
    static SET_CROP: OnceLock<ext::AslSetCropFn> = OnceLock::new();
    *SET_CROP.get_or_init(|| {
        // SAFETY: Typedef matches NDK `ASurfaceTransaction_setCrop` (API 31+).
        unsafe { load_bindgen_fn(libandroid(), c"ASurfaceTransaction_setCrop") }
    })
}

fn api31_on_commit() -> ext::AslSetOnCommitFn {
    static ON_COMMIT: OnceLock<ext::AslSetOnCommitFn> = OnceLock::new();
    *ON_COMMIT.get_or_init(|| {
        // SAFETY: Typedef matches NDK `ASurfaceTransaction_setOnCommit` (API 31+).
        unsafe { load_bindgen_fn(libandroid(), c"ASurfaceTransaction_setOnCommit") }
    })
}

type SetFrameRateWithStrategyFn =
    unsafe extern "C" fn(*mut sys::ASurfaceTransaction, *mut sys::ASurfaceControl, f32, i8, i8);

type SetFrameRateFn =
    unsafe extern "C" fn(*mut sys::ASurfaceTransaction, *mut sys::ASurfaceControl, f32, i8);

#[derive(Clone, Copy)]
enum FrameRateApi {
    Api31(SetFrameRateWithStrategyFn),
    Api30(SetFrameRateFn),
}

fn frame_rate_api() -> Option<FrameRateApi> {
    static API: OnceLock<Option<FrameRateApi>> = OnceLock::new();
    *API.get_or_init(|| {
        let lib = libandroid();
        // SAFETY: Typedefs match NDK `<android/surface_control.h>` (API 30/31+).
        unsafe {
            let api31: ext::AslSetFrameRateWithStrategyFn =
                load_bindgen_fn(lib, c"ASurfaceTransaction_setFrameRateWithChangeStrategy");
            if let Some(f) = api31 {
                let checked: SetFrameRateWithStrategyFn = f;
                return Some(FrameRateApi::Api31(checked));
            }
            let api30: ext::AslSetFrameRateFn =
                load_bindgen_fn(lib, c"ASurfaceTransaction_setFrameRate");
            api30.map(|f| {
                let checked: SetFrameRateFn = f;
                FrameRateApi::Api30(checked)
            })
        }
    })
}

/// Applies API 31+ `ASurfaceTransaction_setCrop` when supported; no-op on API < 31.
///
/// # Safety
/// `tx` and `sc` must be live `ASurfaceTransaction*` and `ASurfaceControl*` pointers.
pub unsafe fn set_crop(
    tx: *mut sys::ASurfaceTransaction,
    sc: *mut sys::ASurfaceControl,
    crop: &Rect,
) {
    if let Some(set_crop_fn) = api31_set_crop() {
        // SAFETY: Caller guarantees `tx` and `sc` are live.
        unsafe {
            set_crop_fn(tx, sc, crop);
        }
    }
}

/// Registers an API 31+ `ASurfaceTransaction_setOnCommit` callback when supported.
///
/// `make_context` is invoked only when `ASurfaceTransaction_setOnCommit` is available on the
/// running device, preventing context leaks on API < 31.
///
/// # Safety
/// `tx` must be a live `ASurfaceTransaction*` pointer, and the pointer returned by `make_context`
/// must satisfy `callback`'s ownership contract.
pub unsafe fn set_on_commit_with<F>(
    tx: *mut sys::ASurfaceTransaction,
    make_context: F,
    callback: OnCommitCallback,
) where
    F: FnOnce() -> *mut c_void,
{
    if let Some(set_on_commit) = api31_on_commit() {
        let context = make_context();
        // SAFETY: Caller guarantees `tx` is live and `context` matches `callback`.
        unsafe {
            set_on_commit(tx, context, Some(callback));
        }
    }
}

/// Applies an optional API 30/31+ SurfaceFlinger frame-rate vote onto `sc`; no-op on API 29.
///
/// # Safety
/// `tx` and `sc` must be live `ASurfaceTransaction*` and `ASurfaceControl*` pointers.
pub unsafe fn set_frame_rate(
    tx: *mut sys::ASurfaceTransaction,
    sc: *mut sys::ASurfaceControl,
    frame_rate_hz: f32,
) {
    match frame_rate_api() {
        Some(FrameRateApi::Api31(f)) => {
            // SAFETY: Caller guarantees `tx` and `sc` are live.
            unsafe {
                f(
                    tx,
                    sc,
                    frame_rate_hz,
                    ext::ASL_FRAME_RATE_COMPATIBILITY_DEFAULT,
                    ext::ASL_CHANGE_FRAME_RATE_ONLY_IF_SEAMLESS,
                );
            }
        }
        Some(FrameRateApi::Api30(f)) => {
            // SAFETY: Caller guarantees `tx` and `sc` are live.
            unsafe {
                f(
                    tx,
                    sc,
                    frame_rate_hz,
                    ext::ASL_FRAME_RATE_COMPATIBILITY_DEFAULT,
                );
            }
        }
        None => {}
    }
}
