//! Android `ASurfaceControl` / `ASurfaceTransaction` API 29 bindings (generated from NDK
//! `<android/surface_control.h>` via `bindgen`) and optional API 30/31+ extensions resolved
//! dynamically from `libandroid.so` via `dlsym`.

use std::ffi::c_void;
use std::sync::OnceLock;

use crate::dl::{libandroid_handle, load_sym};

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

/// Exact C ABI equivalent of NDK `ARect` (`<android/rect.h>`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Callback signature for API 31+ `ASurfaceTransaction_setOnCommit`.
pub type OnCommitCallback = unsafe extern "C" fn(context: *mut c_void, stats: *mut c_void);

type SetCropFn = unsafe extern "C" fn(*mut c_void, *mut c_void, *const Rect);
type SetOnCommitFn = unsafe extern "C" fn(*mut c_void, *mut c_void, Option<OnCommitCallback>);

fn api31_set_crop() -> Option<SetCropFn> {
    static SET_CROP: OnceLock<Option<SetCropFn>> = OnceLock::new();
    *SET_CROP.get_or_init(|| {
        // SAFETY: Signature matches Android NDK `ASurfaceTransaction_setCrop` (API 31+).
        unsafe { load_sym(libandroid_handle(), c"ASurfaceTransaction_setCrop") }
    })
}

fn api31_on_commit() -> Option<SetOnCommitFn> {
    static ON_COMMIT: OnceLock<Option<SetOnCommitFn>> = OnceLock::new();
    *ON_COMMIT.get_or_init(|| {
        // SAFETY: Signature matches Android NDK `ASurfaceTransaction_setOnCommit` (API 31+).
        unsafe { load_sym(libandroid_handle(), c"ASurfaceTransaction_setOnCommit") }
    })
}

const ANATIVEWINDOW_FRAME_RATE_COMPATIBILITY_DEFAULT: i8 = 0;
const ANATIVEWINDOW_CHANGE_FRAME_RATE_ONLY_IF_SEAMLESS: i8 = 0;

#[derive(Clone, Copy)]
enum FrameRateApi {
    Api31(unsafe extern "C" fn(*mut c_void, *mut c_void, f32, i8, i8)),
    Api30(unsafe extern "C" fn(*mut c_void, *mut c_void, f32, i8)),
}

fn frame_rate_api() -> Option<FrameRateApi> {
    static API: OnceLock<Option<FrameRateApi>> = OnceLock::new();
    *API.get_or_init(|| {
        let handle = libandroid_handle();
        // SAFETY: Signatures match Android NDK `<android/surface_control.h>` (API 30/31+).
        unsafe {
            if let Some(f) = load_sym(
                handle,
                c"ASurfaceTransaction_setFrameRateWithChangeStrategy",
            ) {
                return Some(FrameRateApi::Api31(f));
            }
            load_sym(handle, c"ASurfaceTransaction_setFrameRate").map(FrameRateApi::Api30)
        }
    })
}

/// Applies API 31+ `ASurfaceTransaction_setCrop` when supported; no-op on API < 31.
///
/// # Safety
/// `tx` and `sc` must be live `ASurfaceTransaction*` and `ASurfaceControl*` pointers.
pub unsafe fn set_crop(tx: *mut c_void, sc: *mut c_void, crop: &Rect) {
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
pub unsafe fn set_on_commit_with<F>(tx: *mut c_void, make_context: F, callback: OnCommitCallback)
where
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
pub unsafe fn set_frame_rate(tx: *mut c_void, sc: *mut c_void, frame_rate_hz: f32) {
    match frame_rate_api() {
        Some(FrameRateApi::Api31(f)) => {
            // SAFETY: Caller guarantees `tx` and `sc` are live.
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
            // SAFETY: Caller guarantees `tx` and `sc` are live.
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
