//! Optional AOSP LL-NDK/VNDK `libnativewindow.so` `ANativeWindow_query` wrapper.
//!
//! Resolves `ANativeWindow_query` dynamically from `libnativewindow.so` via `dlsym` so consumer
//! shared libraries retain zero non-NDK ELF imports and degrade cleanly when a query is unsupported.

/// Stable AOSP `<vndk/window.h>` `ANativeWindowQuery` integer query codes.
#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeWindowQuery {
    MinUndequeuedBuffers = 3,
    DefaultWidth = 6,
    DefaultHeight = 7,
    TransformHint = 8,
    MinSwapInterval = 0x10000,
    MaxSwapInterval = 0x10001,
}

/// Snapshot of integer attributes probed from an `ANativeWindow` via `ANativeWindow_query`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NativeWindowMetrics {
    pub default_width: Option<i32>,
    pub default_height: Option<i32>,
    pub transform_hint: Option<i32>,
    pub min_undequeued_buffers: Option<i32>,
    pub min_swap_interval: Option<i32>,
    pub max_swap_interval: Option<i32>,
}

impl NativeWindowMetrics {
    /// Normalizes raw `ANativeWindow_query` outputs, filtering out non-positive dimensions and
    /// negative counts/intervals.
    pub fn from_raw_values(
        default_width: Option<i32>,
        default_height: Option<i32>,
        transform_hint: Option<i32>,
        min_undequeued_buffers: Option<i32>,
        min_swap_interval: Option<i32>,
        max_swap_interval: Option<i32>,
    ) -> Self {
        Self {
            default_width: default_width.filter(|&v| v > 0),
            default_height: default_height.filter(|&v| v > 0),
            transform_hint: transform_hint.filter(|&v| v >= 0),
            min_undequeued_buffers: min_undequeued_buffers.filter(|&v| v >= 0),
            min_swap_interval: min_swap_interval.filter(|&v| v >= 0),
            max_swap_interval: max_swap_interval.filter(|&v| v >= 0),
        }
    }
}

/// Clamps `desired` into `[min_interval, max_interval]` when bounds are valid.
///
/// Negative bounds are ignored; if `min_interval > max_interval`, the inconsistent upper bound is
/// ignored so the lower bound still holds without panicking.
pub fn clamp_swap_interval(
    desired: i32,
    min_interval: Option<i32>,
    max_interval: Option<i32>,
) -> i32 {
    let min = min_interval.filter(|&v| v >= 0);
    let max = max_interval.filter(|&v| v >= 0);
    let mut val = desired;
    if let Some(lo) = min {
        val = val.max(lo);
    }
    if let Some(hi) = max
        && min.is_none_or(|lo| hi >= lo)
    {
        val = val.min(hi);
    }
    val
}

#[cfg(target_os = "android")]
mod android {
    use std::ffi::c_int;
    use std::ptr::NonNull;
    use std::sync::OnceLock;

    use crate::dl::{libnativewindow, load_sym};

    use super::{NativeWindowMetrics, NativeWindowQuery};

    type QueryIntFn = unsafe extern "C" fn(
        window: *const ndk_sys::ANativeWindow,
        query: c_int,
        value: *mut c_int,
    ) -> c_int;

    fn query_int_fn() -> Option<QueryIntFn> {
        static FN: OnceLock<Option<QueryIntFn>> = OnceLock::new();
        *FN.get_or_init(|| {
            // SAFETY: Matches AOSP `<vndk/window.h>` `int ANativeWindow_query(const ANativeWindow*, int, int*)`.
            unsafe { load_sym::<QueryIntFn>(libnativewindow(), c"ANativeWindow_query") }
        })
    }

    /// Sets the `ADataSpace` for all subsequent buffers queued to `window` via
    /// `ANativeWindow_setBuffersDataSpace` (Android NDK API 28+).
    ///
    /// Call after `eglCreateWindowSurface` because EGL resets window dataspace to
    /// `ADATASPACE_UNKNOWN` during surface creation when `EGL_GL_COLORSPACE` is unset.
    ///
    /// # Safety
    /// `window` must point to a live `ANativeWindow` for the duration of this call.
    pub unsafe fn set_buffers_data_space(
        window: NonNull<ndk_sys::ANativeWindow>,
        dataspace: i32,
    ) -> Result<(), i32> {
        // SAFETY: Caller guarantees `window` is live; `ANativeWindow_setBuffersDataSpace` is
        // statically exported by `libnativewindow.so` since NDK API 28 (<= minSdk 29).
        let rc = unsafe { ndk_sys::ANativeWindow_setBuffersDataSpace(window.as_ptr(), dataspace) };
        if rc == 0 { Ok(()) } else { Err(rc) }
    }

    /// Queries an integer attribute from a live `ANativeWindow*` via `libnativewindow.so`
    /// `ANativeWindow_query`. Returns `None` if the symbol is unavailable or the window rejects
    /// the query.
    ///
    /// # Safety
    /// `window` must point to a live `ANativeWindow` for the duration of this call.
    pub unsafe fn query_int(
        window: NonNull<ndk_sys::ANativeWindow>,
        query: NativeWindowQuery,
    ) -> Option<i32> {
        let f = query_int_fn()?;
        let mut value: c_int = 0;
        // SAFETY: Caller guarantees `window` is live and `value` is valid output storage.
        let rc = unsafe { f(window.as_ptr(), query as c_int, &mut value) };
        (rc == 0).then_some(value)
    }

    /// Probes the standard integer `NativeWindowMetrics` from a live `ANativeWindow*`.
    ///
    /// Call after `eglCreateWindowSurface` (or another producer `connect`) so compositor-populated
    /// fields such as `default_width`, `default_height`, and `transform_hint` are initialized.
    ///
    /// # Safety
    /// `window` must point to a live `ANativeWindow` for the duration of this call.
    pub unsafe fn probe_window_metrics(
        window: NonNull<ndk_sys::ANativeWindow>,
    ) -> NativeWindowMetrics {
        // SAFETY: Caller guarantees `window` is live across these queries.
        unsafe {
            NativeWindowMetrics::from_raw_values(
                query_int(window, NativeWindowQuery::DefaultWidth),
                query_int(window, NativeWindowQuery::DefaultHeight),
                query_int(window, NativeWindowQuery::TransformHint),
                query_int(window, NativeWindowQuery::MinUndequeuedBuffers),
                query_int(window, NativeWindowQuery::MinSwapInterval),
                query_int(window, NativeWindowQuery::MaxSwapInterval),
            )
        }
    }
}

#[cfg(target_os = "android")]
pub use android::{probe_window_metrics, query_int, set_buffers_data_space};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_swap_interval_handles_valid_partial_and_inconsistent_bounds() {
        assert_eq!(clamp_swap_interval(0, None, None), 0);
        assert_eq!(clamp_swap_interval(0, Some(1), Some(2)), 1);
        assert_eq!(clamp_swap_interval(3, Some(0), Some(1)), 1);
        assert_eq!(clamp_swap_interval(0, Some(0), Some(1)), 0);
        assert_eq!(clamp_swap_interval(0, Some(1), None), 1);
        assert_eq!(clamp_swap_interval(2, None, Some(1)), 1);
        // Contradictory range (min > max): keep lower bound without panicking.
        assert_eq!(clamp_swap_interval(0, Some(1), Some(0)), 1);
        // Negative bounds are ignored.
        assert_eq!(clamp_swap_interval(0, Some(-1), Some(-1)), 0);
    }

    #[test]
    fn metrics_filter_invalid_raw_values() {
        let m = NativeWindowMetrics::from_raw_values(
            Some(0),
            Some(-10),
            Some(-1),
            Some(-2),
            Some(0),
            Some(1),
        );
        assert_eq!(
            m,
            NativeWindowMetrics {
                default_width: None,
                default_height: None,
                transform_hint: None,
                min_undequeued_buffers: None,
                min_swap_interval: Some(0),
                max_swap_interval: Some(1),
            }
        );

        let ok = NativeWindowMetrics::from_raw_values(
            Some(1080),
            Some(2400),
            Some(0),
            Some(2),
            Some(0),
            Some(1),
        );
        assert_eq!(ok.default_width, Some(1080));
        assert_eq!(ok.default_height, Some(2400));
        assert_eq!(ok.transform_hint, Some(0));
        assert_eq!(ok.min_undequeued_buffers, Some(2));
    }

    #[cfg(target_os = "android")]
    #[test]
    fn android_query_image_reader_native_window() {
        let mut reader: *mut ndk_sys::AImageReader = std::ptr::null_mut();
        // SAFETY: Valid output pointer and API 24+ `AImageReader_new` parameters.
        let rc = unsafe {
            ndk_sys::AImageReader_new(
                320,
                240,
                ndk_sys::AHardwareBuffer_Format::AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM.0 as i32,
                2,
                &mut reader,
            )
        };
        assert_eq!(
            rc,
            ndk_sys::media_status_t(0),
            "AImageReader_new failed: {rc:?}"
        );
        assert!(!reader.is_null());

        let mut win: *mut ndk_sys::ANativeWindow = std::ptr::null_mut();
        // SAFETY: `reader` is live and `win` is valid output storage.
        let win_rc = unsafe { ndk_sys::AImageReader_getWindow(reader, &mut win) };
        assert_eq!(
            win_rc,
            ndk_sys::media_status_t(0),
            "AImageReader_getWindow failed: {win_rc:?}"
        );
        let win_nn = std::ptr::NonNull::new(win).expect("AImageReader_getWindow returned null");

        // SAFETY: `win_nn` stays live until `AImageReader_delete(reader)`.
        let pre_connect = unsafe { probe_window_metrics(win_nn) };
        assert!(
            pre_connect.min_undequeued_buffers.is_some()
                && pre_connect.min_swap_interval.is_some()
                && pre_connect.max_swap_interval.is_some(),
            "expected ANativeWindow_query metrics from AImageReader window, got {pre_connect:?}"
        );

        // Connecting a producer (`ANativeWindow_lock`) populates `mDefaultWidth` / `mDefaultHeight`.
        let mut buf = std::mem::MaybeUninit::<ndk_sys::ANativeWindow_Buffer>::uninit();
        // SAFETY: `win_nn` is a live `AImageReader` producer window and `buf` is valid out storage.
        let lock_rc = unsafe {
            ndk_sys::ANativeWindow_lock(win_nn.as_ptr(), buf.as_mut_ptr(), std::ptr::null_mut())
        };
        assert_eq!(lock_rc, 0, "ANativeWindow_lock failed: {lock_rc}");
        // SAFETY: Matching unlock for the successful lock above.
        let unlock_rc = unsafe { ndk_sys::ANativeWindow_unlockAndPost(win_nn.as_ptr()) };
        assert_eq!(
            unlock_rc, 0,
            "ANativeWindow_unlockAndPost failed: {unlock_rc}"
        );

        // SAFETY: `win_nn` stays live until `AImageReader_delete(reader)`.
        let post_connect = unsafe { probe_window_metrics(win_nn) };
        assert_eq!(
            post_connect.default_width,
            Some(320),
            "unexpected post-connect metrics: {post_connect:?}"
        );
        assert_eq!(
            post_connect.default_height,
            Some(240),
            "unexpected post-connect metrics: {post_connect:?}"
        );

        // SAFETY: Deleting our owned `AImageReader` once.
        unsafe { ndk_sys::AImageReader_delete(reader) };
    }
}
