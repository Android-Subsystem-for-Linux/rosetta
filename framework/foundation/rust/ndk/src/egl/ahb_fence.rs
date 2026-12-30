//! Shared `AHardwareBuffer` -> `EGLImageKHR` import and `EGL_ANDROID_native_fence_sync` helpers
//! (with `eglClientWaitSyncKHR` and bounded CPU `poll(2)` fallbacks) reusable across EGL contexts.

use std::ffi::{c_int, c_uint};
use std::os::fd::{AsFd, FromRawFd, IntoRawFd, OwnedFd};
use std::time::Duration;

use crate::ahb::OwnedAhb;
use crate::sync_file::wait_fd_timeout;

use super::{
    EGL_CONDITION_SATISFIED_KHR, EGL_FALSE, EGL_IMAGE_PRESERVED_KHR, EGL_NATIVE_BUFFER_ANDROID,
    EGL_NO_CONTEXT, EGL_NO_IMAGE_KHR, EGL_NO_NATIVE_FENCE_FD_ANDROID, EGL_NO_SYNC_KHR, EGL_NONE,
    EGL_SYNC_FLUSH_COMMANDS_BIT_KHR, EGL_SYNC_NATIVE_FENCE_ANDROID,
    EGL_SYNC_NATIVE_FENCE_FD_ANDROID, EGL_TRUE, EglApi, EglBoolean, EglDisplay, EglImageKhr,
    EglInt, EglSyncKhr, EglTimeKhr, PFNEGLCLIENTWAITSYNCKHRPROC, egl_err, glFlush,
    has_egl_extension,
};

/// Default bounded fallback wait timeout when GPU-side `eglWaitSyncKHR` is unavailable or fails.
pub const DEFAULT_FENCE_FALLBACK_TIMEOUT: Duration = Duration::from_millis(2_000);

/// Resolved `EGL_ANDROID_native_fence_sync` entry points verified supported on an `EGLDisplay`.
#[derive(Clone, Copy)]
pub struct EglNativeFence {
    create_sync: unsafe extern "C" fn(EglDisplay, c_uint, *const EglInt) -> EglSyncKhr,
    destroy_sync: unsafe extern "C" fn(EglDisplay, EglSyncKhr) -> EglBoolean,
    wait_sync: unsafe extern "C" fn(EglDisplay, EglSyncKhr, EglInt) -> EglInt,
    client_wait_sync: PFNEGLCLIENTWAITSYNCKHRPROC,
    dup_native_fence_fd: unsafe extern "C" fn(EglDisplay, EglSyncKhr) -> c_int,
}

impl EglNativeFence {
    /// Probes whether `display` advertises `EGL_ANDROID_native_fence_sync` and all required
    /// function pointers are resolved in `api`.
    ///
    /// # Safety
    /// `display` must be an initialized `EGLDisplay`.
    pub unsafe fn probe(display: EglDisplay, api: &EglApi) -> Option<Self> {
        // SAFETY: Caller guarantees `display` is initialized.
        if !unsafe { has_egl_extension(display, "EGL_ANDROID_native_fence_sync") } {
            return None;
        }
        Some(Self {
            create_sync: api.egl_create_sync_khr?,
            destroy_sync: api.egl_destroy_sync_khr?,
            wait_sync: api.egl_wait_sync_khr?,
            client_wait_sync: api.egl_client_wait_sync_khr,
            dup_native_fence_fd: api.egl_dup_native_fence_fd?,
        })
    }

    /// Inserts an `EGL_SYNC_NATIVE_FENCE_ANDROID` into the current GLES command stream, flushes,
    /// and exports a kernel `sync_file` FD that signals when all prior GPU commands complete.
    ///
    /// # Safety
    /// A GLES context belonging to `display` must be current on this thread.
    pub unsafe fn create_fence_fd(&self, display: EglDisplay) -> Result<OwnedFd, String> {
        let attrs = [EGL_NONE];
        // SAFETY: Context is current on `display`; `attrs` is `EGL_NONE`-terminated.
        let sync =
            unsafe { (self.create_sync)(display, EGL_SYNC_NATIVE_FENCE_ANDROID, attrs.as_ptr()) };
        if sync == EGL_NO_SYNC_KHR {
            // SAFETY: Context is current; flush submitted commands before reporting error.
            unsafe { glFlush() };
            return Err(format!(
                "eglCreateSyncKHR(NATIVE_FENCE) failed (eglError=0x{:x})",
                egl_err()
            ));
        }
        // SAFETY: `EGL_ANDROID_native_fence_sync` requires flushing before duping the fence FD.
        unsafe { glFlush() };
        // SAFETY: `sync` is a live native fence sync on `display`.
        let raw_fd = unsafe { (self.dup_native_fence_fd)(display, sync) };
        // SAFETY: Client sync object can be destroyed immediately after duping its FD.
        unsafe { (self.destroy_sync)(display, sync) };
        if raw_fd == EGL_NO_NATIVE_FENCE_FD_ANDROID || raw_fd < 0 {
            return Err(format!(
                "eglDupNativeFenceFDANDROID failed (fd={raw_fd}, eglError=0x{:x})",
                egl_err()
            ));
        }
        // SAFETY: `eglDupNativeFenceFDANDROID` returns a freshly duplicated owned `sync_file` FD.
        Ok(unsafe { OwnedFd::from_raw_fd(raw_fd) })
    }

    /// Orders subsequent GPU work on `display` after `fd` using `eglWaitSyncKHR`, falling back to
    /// bounded `eglClientWaitSyncKHR` if server-side wait fails, or bounded CPU `poll(2)` if
    /// `eglCreateSyncKHR` rejects `fd`.
    ///
    /// # Safety
    /// A GLES context belonging to `display` must be current on this thread.
    pub unsafe fn wait_fence_fd(
        &self,
        display: EglDisplay,
        fd: OwnedFd,
        fallback_timeout: Duration,
    ) -> Result<(), String> {
        let raw_fd = fd.into_raw_fd();
        let attrs = [EGL_SYNC_NATIVE_FENCE_FD_ANDROID, raw_fd, EGL_NONE];
        // SAFETY: `raw_fd` is an open FD; EGL takes ownership iff `create_sync` succeeds.
        let sync =
            unsafe { (self.create_sync)(display, EGL_SYNC_NATIVE_FENCE_ANDROID, attrs.as_ptr()) };
        if sync == EGL_NO_SYNC_KHR {
            // SAFETY: EGL did not consume `raw_fd` on failure; reclaim ownership and CPU-wait.
            let reclaimed = unsafe { OwnedFd::from_raw_fd(raw_fd) };
            return wait_fd_timeout(reclaimed.as_fd(), fallback_timeout);
        }

        // SAFETY: `sync` is valid on `display`; enqueue server-side wait then destroy handle.
        let waited = unsafe { (self.wait_sync)(display, sync, 0) };
        let result = if waited == EGL_FALSE as EglInt {
            if let Some(client_wait) = self.client_wait_sync {
                let timeout_ns = fallback_timeout.as_nanos().min(u64::MAX as u128) as EglTimeKhr;
                // SAFETY: Server wait failed; fall back to bounded client wait before destroying `sync`.
                let status = unsafe {
                    client_wait(display, sync, EGL_SYNC_FLUSH_COMMANDS_BIT_KHR, timeout_ns)
                };
                if status == EGL_CONDITION_SATISFIED_KHR {
                    Ok(())
                } else {
                    Err(format!(
                        "eglClientWaitSyncKHR failed (status=0x{status:x}, eglError=0x{:x})",
                        egl_err()
                    ))
                }
            } else {
                Err(format!(
                    "eglWaitSyncKHR failed (eglError=0x{:x}) and eglClientWaitSyncKHR is unavailable",
                    egl_err()
                ))
            }
        } else {
            Ok(())
        };
        // SAFETY: Releasing client sync handle; GPU stream retains its wait dependency.
        unsafe { (self.destroy_sync)(display, sync) };
        result
    }
}

/// Inserts a native fence sync and exports its FD when `native_fence` is available, or flushes
/// the current GLES command stream and returns an error otherwise.
///
/// # Safety
/// A GLES context belonging to `display` must be current on this thread.
pub unsafe fn create_native_fence_fd(
    display: EglDisplay,
    native_fence: Option<EglNativeFence>,
) -> Result<OwnedFd, String> {
    let Some(f) = native_fence else {
        // SAFETY: Caller guarantees a GLES context is current.
        unsafe { glFlush() };
        return Err("EGL_ANDROID_native_fence_sync is unavailable".into());
    };
    // SAFETY: Caller guarantees a GLES context belonging to `display` is current.
    unsafe { f.create_fence_fd(display) }
}

/// Waits on `fd` via `eglWaitSyncKHR` (with `eglClientWaitSyncKHR` fallback) when `native_fence`
/// is available, or falls back to bounded CPU `poll(2)` via [`wait_fd_timeout`].
///
/// # Safety
/// When `native_fence` is `Some`, a GLES context belonging to `display` must be current on this
/// thread.
pub unsafe fn wait_native_fence_fd(
    display: EglDisplay,
    native_fence: Option<EglNativeFence>,
    fd: OwnedFd,
    fallback_timeout: Duration,
) -> Result<(), String> {
    match native_fence {
        // SAFETY: Caller guarantees a GLES context belonging to `display` is current.
        Some(f) => unsafe { f.wait_fence_fd(display, fd, fallback_timeout) },
        None => wait_fd_timeout(fd.as_fd(), fallback_timeout),
    }
}

/// Imports an [`OwnedAhb`] into an `EGLImageKHR` on `display`.
///
/// # Safety
/// `display` must be an initialized `EGLDisplay`.
pub unsafe fn create_egl_image_from_ahb(
    display: EglDisplay,
    api: &EglApi,
    ahb: &OwnedAhb,
) -> Result<EglImageKhr, String> {
    // SAFETY: `ahb` holds a live owned `AHardwareBuffer*`.
    let client_buf = unsafe { (api.egl_get_native_client_buffer)(ahb.as_ptr().cast()) };
    if client_buf.is_null() {
        return Err("eglGetNativeClientBufferANDROID returned null".into());
    }
    let attrs = [EGL_IMAGE_PRESERVED_KHR, EGL_TRUE as EglInt, EGL_NONE];
    // SAFETY: Importing Android native client buffer into `EGLImageKHR` on `display`.
    let img = unsafe {
        (api.egl_create_image_khr)(
            display,
            EGL_NO_CONTEXT,
            EGL_NATIVE_BUFFER_ANDROID,
            client_buf,
            attrs.as_ptr(),
        )
    };
    if img == EGL_NO_IMAGE_KHR {
        return Err(format!(
            "eglCreateImageKHR(EGL_NATIVE_BUFFER_ANDROID) failed (eglError=0x{:x})",
            egl_err()
        ));
    }
    Ok(img)
}

/// Destroys an `EGLImageKHR` previously created on `display` (no-op for `EGL_NO_IMAGE_KHR`).
///
/// # Safety
/// `img` must be `EGL_NO_IMAGE_KHR` or a live `EGLImageKHR` from `display` not used again.
pub unsafe fn destroy_egl_image(display: EglDisplay, api: &EglApi, img: EglImageKhr) {
    if img != EGL_NO_IMAGE_KHR {
        // SAFETY: Caller guarantees `img` belongs to `display` and is no longer referenced.
        unsafe {
            (api.egl_destroy_image_khr)(display, img);
        }
    }
}
