#[path = "../../gfxstream/api.rs"]
mod api;

use api::{Swap, WindowApi};
use libloading::Library;
use std::{ffi::c_void, ptr::NonNull, sync::OnceLock};

struct Provider {
    api: &'static WindowApi,
    _library: Library,
}

impl Provider {
    fn get() -> Result<&'static WindowApi, String> {
        static PROVIDER: OnceLock<Result<Provider, String>> = OnceLock::new();
        PROVIDER
            .get_or_init(|| {
                let path = crate::backend::library_path("libwinsys-window.so")?;
                // SAFETY: this is winsys's private window provider built from the same Rust ABI.
                let lib = unsafe { Library::new(&path) }
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                // SAFETY: the immutable table is exported by the retained DSO for its entire lifetime.
                let api = unsafe {
                    &**lib
                        .get::<*const WindowApi>(b"winsys_window_api\0")
                        .map_err(|e| e.to_string())?
                };
                Ok(Provider { api, _library: lib })
            })
            .as_ref()
            .map(|p| p.api)
            .map_err(Clone::clone)
    }
}

pub(crate) struct Window {
    api: &'static WindowApi,
    state: NonNull<c_void>,
    native: usize,
    interval_bounds: std::ops::RangeInclusive<i32>,
}

// SAFETY: all stateful operations run under the owning EGL surface's mutex.
unsafe impl Send for Window {}

impl Window {
    pub fn new(
        wl_display: *mut c_void,
        wl_egl_window: *mut c_void,
        interval_bounds: std::ops::RangeInclusive<i32>,
    ) -> Result<Self, String> {
        let api = Provider::get()?;
        // SAFETY: the provider borrows wl_display/wl_egl_window and returns one owned window.
        let window = unsafe { (api.create)(wl_display, wl_egl_window) };
        let state = NonNull::new(window.state)
            .ok_or_else(|| format!("could not open Wayland window {wl_egl_window:p}"))?;
        let mut result = Self {
            api,
            state,
            native: window.native,
            interval_bounds,
        };
        result.interval(1);
        Ok(result)
    }

    pub fn handle(&self) -> usize {
        self.native
    }

    pub fn interval(&mut self, n: i32) {
        // SAFETY: the owner serializes updates to this live window.
        unsafe {
            (self.api.interval)(
                self.state.as_ptr(),
                n.clamp(*self.interval_bounds.start(), *self.interval_bounds.end()),
            )
        }
    }

    pub unsafe fn swap(&mut self, d: *const c_void, s: *const c_void, f: Swap) -> bool {
        // SAFETY: the caller retains the EGL display, surface, and matching backend swap function.
        unsafe { (self.api.swap)(self.state.as_ptr(), d, s, f) }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: the final owner releases the allocation through the same provider.
        unsafe { (self.api.destroy)(self.state.as_ptr()) }
    }
}
