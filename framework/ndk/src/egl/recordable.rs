//! Recordable OpenGL ES 3.x EGL context (`EGL_RECORDABLE_ANDROID`) with surfaceless binding
//! (`EGL_KHR_surfaceless_context`), MediaCodec input `EGLSurface` support, `AHardwareBuffer`
//! `EGLImageKHR` import, and Android native fence sync helpers.

use std::ffi::{c_int, c_uint};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd};
use std::ptr::NonNull;
use std::time::{Duration, Instant};

use crate::ahb::OwnedAhb;

use super::{
    EGL_ALPHA_SIZE, EGL_BLUE_SIZE, EGL_CONTEXT_CLIENT_VERSION, EGL_DEFAULT_DISPLAY, EGL_FALSE,
    EGL_GREEN_SIZE, EGL_HEIGHT, EGL_IMAGE_PRESERVED_KHR, EGL_NATIVE_BUFFER_ANDROID, EGL_NO_CONTEXT,
    EGL_NO_DISPLAY, EGL_NO_IMAGE_KHR, EGL_NO_NATIVE_FENCE_FD_ANDROID, EGL_NO_SURFACE,
    EGL_NO_SYNC_KHR, EGL_NONE, EGL_OPENGL_ES3_BIT, EGL_PBUFFER_BIT, EGL_RECORDABLE_ANDROID,
    EGL_RED_SIZE, EGL_RENDERABLE_TYPE, EGL_SURFACE_TYPE, EGL_SYNC_FLUSH_COMMANDS_BIT_KHR,
    EGL_SYNC_NATIVE_FENCE_ANDROID, EGL_SYNC_NATIVE_FENCE_FD_ANDROID, EGL_TRUE, EGL_WIDTH,
    EGL_WINDOW_BIT, EglApi, EglBoolean, EglConfig, EglContext, EglDisplay, EglImageKhr, EglInt,
    EglSurface, EglSyncKhr, EglTimeKhr, egl_err, eglChooseConfig, eglCreateContext,
    eglCreatePbufferSurface, eglCreateWindowSurface, eglDestroyContext, eglDestroySurface,
    eglGetDisplay, eglInitialize, eglMakeCurrent, eglSwapBuffers, glFlush, has_egl_extension,
};

#[derive(Clone, Copy)]
struct NativeFenceFns {
    create_sync: unsafe extern "C" fn(EglDisplay, c_uint, *const EglInt) -> EglSyncKhr,
    destroy_sync: unsafe extern "C" fn(EglDisplay, EglSyncKhr) -> EglBoolean,
    wait_sync: unsafe extern "C" fn(EglDisplay, EglSyncKhr, EglInt) -> EglInt,
    dup_native_fence_fd: unsafe extern "C" fn(EglDisplay, EglSyncKhr) -> c_int,
}

const FENCE_FALLBACK_TIMEOUT: Duration = Duration::from_millis(2_000);

/// Owned OpenGL ES 3.x EGL context configured for `ANativeWindow` / `MediaCodec` input surfaces
/// (`EGL_RECORDABLE_ANDROID`), bound surfaceless via `EGL_KHR_surfaceless_context` (with an
/// isolated 1x1 pbuffer fallback only if surfaceless binding is unsupported).
///
/// Dropping this context unbinds and destroys only its private context and fallback pbuffer — it
/// never calls `eglTerminate(EGL_DEFAULT_DISPLAY)` so other process users remain intact.
pub struct EglRecordableContext {
    display: EglDisplay,
    config: EglConfig,
    context: EglContext,
    fallback_pbuffer: EglSurface,
    api: &'static EglApi,
    native_fence: Option<NativeFenceFns>,
    surfaceless: bool,
}

impl EglRecordableContext {
    /// Initializes an ES 3.x recordable EGL context on `EGL_DEFAULT_DISPLAY` and makes it current.
    pub fn new() -> Result<Self, String> {
        let api = EglApi::load()?;
        let display = init_default_display()?;
        let config = choose_recordable_config(display)?;

        let ctx_attribs: [EglInt; 3] = [EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE];
        // SAFETY: `display` and `config` are valid; `ctx_attribs` is `EGL_NONE`-terminated.
        let context =
            unsafe { eglCreateContext(display, config, EGL_NO_CONTEXT, ctx_attribs.as_ptr()) };
        if context == EGL_NO_CONTEXT {
            return Err(format!(
                "eglCreateContext(ES3 recordable) failed (eglError=0x{:x})",
                egl_err()
            ));
        }

        let (fallback_pbuffer, surfaceless) = match bind_initial_context(display, context) {
            Ok(pair) => pair,
            Err(err) => {
                // SAFETY: Releasing freshly created context on initial bind failure.
                unsafe { eglDestroyContext(display, context) };
                return Err(err);
            }
        };

        // SAFETY: `display` was initialized via `eglInitialize` above.
        let native_fence = if unsafe { has_egl_extension(display, "EGL_ANDROID_native_fence_sync") }
            && let (
                Some(create_sync),
                Some(destroy_sync),
                Some(wait_sync),
                Some(dup_native_fence_fd),
            ) = (
                api.egl_create_sync_khr,
                api.egl_destroy_sync_khr,
                api.egl_wait_sync_khr,
                api.egl_dup_native_fence_fd,
            ) {
            Some(NativeFenceFns {
                create_sync,
                destroy_sync,
                wait_sync,
                dup_native_fence_fd,
            })
        } else {
            None
        };

        Ok(Self {
            display,
            config,
            context,
            fallback_pbuffer,
            api,
            native_fence,
            surfaceless,
        })
    }

    pub fn display(&self) -> EglDisplay {
        self.display
    }

    pub fn config(&self) -> EglConfig {
        self.config
    }

    pub fn context(&self) -> EglContext {
        self.context
    }

    pub fn api(&self) -> &'static EglApi {
        self.api
    }

    pub fn has_native_fence(&self) -> bool {
        self.native_fence.is_some()
    }

    pub fn is_surfaceless(&self) -> bool {
        self.surfaceless
    }

    /// Creates an `EGLSurface` targeting `native_window` using the recordable `EGLConfig`.
    ///
    /// # Safety
    /// `native_window` must point to a live `ANativeWindow` that outlives the returned `EGLSurface`.
    pub unsafe fn create_window_surface(
        &self,
        native_window: NonNull<ndk_sys::ANativeWindow>,
    ) -> Result<EglSurface, String> {
        let attrs = [EGL_NONE];
        // SAFETY: Caller guarantees `native_window` is a live `ANativeWindow*`.
        let surface = unsafe {
            eglCreateWindowSurface(
                self.display,
                self.config,
                native_window.as_ptr(),
                attrs.as_ptr(),
            )
        };
        if surface == EGL_NO_SURFACE {
            return Err(format!(
                "eglCreateWindowSurface failed (eglError=0x{:x})",
                egl_err()
            ));
        }
        Ok(surface)
    }

    /// Destroys a window `EGLSurface` created on this context's display.
    ///
    /// # Safety
    /// `surface` must be `EGL_NO_SURFACE` or a valid `EGLSurface` created from this context that
    /// is not used again after this call.
    pub unsafe fn destroy_surface(&self, surface: EglSurface) {
        if surface != EGL_NO_SURFACE {
            // SAFETY: Caller guarantees `surface` belongs to `self.display` and is no longer used.
            unsafe { eglDestroySurface(self.display, surface) };
        }
    }

    /// Binds `surface` as the draw/read surface for this context (or surfaceless if `EGL_NO_SURFACE`).
    ///
    /// # Safety
    /// `surface` must be `EGL_NO_SURFACE` or a live `EGLSurface` created on `self.display()`.
    pub unsafe fn make_current(&self, surface: EglSurface) -> Result<(), String> {
        if surface == EGL_NO_SURFACE {
            return self.make_current_surfaceless();
        }
        // SAFETY: Caller guarantees `surface` is a live surface on `self.display`.
        if unsafe { eglMakeCurrent(self.display, surface, surface, self.context) } == EGL_FALSE {
            return Err(format!(
                "eglMakeCurrent(surface) failed (eglError=0x{:x})",
                egl_err()
            ));
        }
        Ok(())
    }

    /// Binds this context without a window surface (using `EGL_NO_SURFACE` when
    /// `EGL_KHR_surfaceless_context` is active, or the 1x1 fallback pbuffer otherwise).
    pub fn make_current_surfaceless(&self) -> Result<(), String> {
        let target = self.fallback_pbuffer;
        // SAFETY: `self.context` belongs to `self.display`; `target` is either `EGL_NO_SURFACE`
        // (verified supported at construction) or `self.fallback_pbuffer`.
        if unsafe { eglMakeCurrent(self.display, target, target, self.context) } == EGL_FALSE {
            return Err(format!(
                "eglMakeCurrent(surfaceless) failed (eglError=0x{:x})",
                egl_err()
            ));
        }
        Ok(())
    }

    /// Sets the presentation timestamp (`pts_ns`, in nanoseconds) on `surface` prior to swap.
    ///
    /// # Safety
    /// `surface` must be a live `EGLSurface` created on `self.display()`.
    pub unsafe fn set_presentation_time(
        &self,
        surface: EglSurface,
        pts_ns: i64,
    ) -> Result<(), String> {
        if surface == EGL_NO_SURFACE {
            return Err("set_presentation_time called with EGL_NO_SURFACE".into());
        }
        let Some(pres_fn) = self.api.egl_presentation_time_android else {
            return Err("eglPresentationTimeANDROID extension unavailable".into());
        };
        // SAFETY: Caller guarantees `surface` is a live surface on `self.display`.
        if unsafe { pres_fn(self.display, surface, pts_ns) } == EGL_FALSE {
            return Err(format!(
                "eglPresentationTimeANDROID(pts_ns={pts_ns}) failed (eglError=0x{:x})",
                egl_err()
            ));
        }
        Ok(())
    }

    /// Submits the current back buffer of `surface` via `eglSwapBuffers`.
    ///
    /// # Safety
    /// `surface` must be a live `EGLSurface` created on `self.display()` and current on this thread.
    pub unsafe fn swap_buffers(&self, surface: EglSurface) -> Result<(), String> {
        if surface == EGL_NO_SURFACE {
            return Err("swap_buffers called with EGL_NO_SURFACE".into());
        }
        // SAFETY: Caller guarantees `surface` is a live current surface on `self.display`.
        if unsafe { eglSwapBuffers(self.display, surface) } == EGL_FALSE {
            return Err(format!(
                "eglSwapBuffers failed (eglError=0x{:x})",
                egl_err()
            ));
        }
        Ok(())
    }

    /// Inserts an `EGL_SYNC_NATIVE_FENCE_ANDROID` into the current GLES command stream, flushes,
    /// and exports a kernel `sync_file` FD that signals when all prior GPU commands complete.
    pub fn create_native_fence_fd(&self) -> Result<OwnedFd, String> {
        let Some(f) = self.native_fence else {
            // SAFETY: Context is current; flush submitted commands before reporting unavailability.
            unsafe { glFlush() };
            return Err("EGL_ANDROID_native_fence_sync is unavailable".into());
        };

        let attrs = [EGL_NONE];
        // SAFETY: Context is current; `attrs` is `EGL_NONE`-terminated.
        let sync =
            unsafe { (f.create_sync)(self.display, EGL_SYNC_NATIVE_FENCE_ANDROID, attrs.as_ptr()) };
        if sync == EGL_NO_SYNC_KHR {
            // SAFETY: Context is current.
            unsafe { glFlush() };
            return Err(format!(
                "eglCreateSyncKHR(NATIVE_FENCE) failed (eglError=0x{:x})",
                egl_err()
            ));
        }
        // SAFETY: `EGL_ANDROID_native_fence_sync` requires flushing before duping the fence FD.
        unsafe { glFlush() };
        // SAFETY: `sync` is a live native fence sync on `self.display`.
        let raw_fd = unsafe { (f.dup_native_fence_fd)(self.display, sync) };
        // SAFETY: Client sync object can be destroyed immediately after duping its FD.
        unsafe { (f.destroy_sync)(self.display, sync) };
        if raw_fd == EGL_NO_NATIVE_FENCE_FD_ANDROID || raw_fd < 0 {
            return Err(format!(
                "eglDupNativeFenceFDANDROID failed (fd={raw_fd}, eglError=0x{:x})",
                egl_err()
            ));
        }
        // SAFETY: `eglDupNativeFenceFDANDROID` returns a freshly duplicated owned `sync_file` FD.
        Ok(unsafe { OwnedFd::from_raw_fd(raw_fd) })
    }

    /// Orders subsequent GPU work after `fd` using `eglWaitSyncKHR` (falling back to bounded CPU
    /// `poll` if `EGL_ANDROID_native_fence_sync` is unavailable or rejects `fd`).
    pub fn wait_native_fence_fd(&self, fd: OwnedFd) -> Result<(), String> {
        let Some(f) = self.native_fence else {
            return poll_fd_cpu(fd.as_fd(), FENCE_FALLBACK_TIMEOUT);
        };

        let raw_fd = fd.into_raw_fd();
        let attrs = [EGL_SYNC_NATIVE_FENCE_FD_ANDROID, raw_fd, EGL_NONE];
        // SAFETY: `raw_fd` is an open FD; EGL takes ownership iff `create_sync` succeeds.
        let sync =
            unsafe { (f.create_sync)(self.display, EGL_SYNC_NATIVE_FENCE_ANDROID, attrs.as_ptr()) };
        if sync == EGL_NO_SYNC_KHR {
            // SAFETY: EGL did not consume `raw_fd` on failure; reclaim ownership and CPU-wait.
            let reclaimed = unsafe { OwnedFd::from_raw_fd(raw_fd) };
            return poll_fd_cpu(reclaimed.as_fd(), FENCE_FALLBACK_TIMEOUT);
        }

        // SAFETY: `sync` is valid on `self.display`; enqueue server-side wait then destroy handle.
        let waited = unsafe { (f.wait_sync)(self.display, sync, 0) };
        if waited == EGL_FALSE as EglInt
            && let Some(client_wait) = self.api.egl_client_wait_sync_khr
        {
            let timeout_ns = FENCE_FALLBACK_TIMEOUT.as_nanos().min(u64::MAX as u128) as EglTimeKhr;
            // SAFETY: Server wait failed; fall back to bounded client wait before destroying `sync`.
            let _ = unsafe {
                client_wait(
                    self.display,
                    sync,
                    EGL_SYNC_FLUSH_COMMANDS_BIT_KHR,
                    timeout_ns,
                )
            };
        }
        // SAFETY: Releasing client sync handle; GPU stream retains its wait dependency.
        unsafe { (f.destroy_sync)(self.display, sync) };
        Ok(())
    }

    /// Imports an [`OwnedAhb`] into an `EGLImageKHR` on this context's display.
    pub fn create_image_from_ahb(&self, ahb: &OwnedAhb) -> Result<EglImageKhr, String> {
        // SAFETY: `ahb` holds a live owned `AHardwareBuffer*`.
        let client_buf = unsafe { (self.api.egl_get_native_client_buffer)(ahb.as_ptr().cast()) };
        if client_buf.is_null() {
            return Err("eglGetNativeClientBufferANDROID returned null".into());
        }
        let attrs = [EGL_IMAGE_PRESERVED_KHR, EGL_TRUE as EglInt, EGL_NONE];
        // SAFETY: Importing Android native client buffer into `EGLImageKHR`.
        let img = unsafe {
            (self.api.egl_create_image_khr)(
                self.display,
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

    /// Destroys an `EGLImageKHR` previously created on this context's display.
    ///
    /// # Safety
    /// `img` must be `EGL_NO_IMAGE_KHR` or a live `EGLImageKHR` from this display that is not
    /// destroyed or referenced again after this call.
    pub unsafe fn destroy_image(&self, img: EglImageKhr) {
        if img != EGL_NO_IMAGE_KHR {
            // SAFETY: Caller guarantees `img` belongs to `self.display` and is no longer used.
            unsafe {
                (self.api.egl_destroy_image_khr)(self.display, img);
            }
        }
    }
}

impl Drop for EglRecordableContext {
    fn drop(&mut self) {
        // SAFETY: Unbind and destroy only our private context and optional pbuffer;
        // never call `eglTerminate(self.display)`.
        unsafe {
            eglMakeCurrent(self.display, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
            if self.fallback_pbuffer != EGL_NO_SURFACE {
                eglDestroySurface(self.display, self.fallback_pbuffer);
            }
            eglDestroyContext(self.display, self.context);
        }
    }
}

fn init_default_display() -> Result<EglDisplay, String> {
    // SAFETY: Querying Android's default EGL display; never terminated during process lifetime.
    let display = unsafe { eglGetDisplay(EGL_DEFAULT_DISPLAY) };
    if display == EGL_NO_DISPLAY {
        return Err("eglGetDisplay(EGL_DEFAULT_DISPLAY) returned EGL_NO_DISPLAY".into());
    }
    let mut major: EglInt = 0;
    let mut minor: EglInt = 0;
    // SAFETY: `display` is valid and `major`/`minor` are stack outputs.
    if unsafe { eglInitialize(display, &mut major, &mut minor) } == EGL_FALSE {
        return Err(format!("eglInitialize failed (eglError=0x{:x})", egl_err()));
    }
    Ok(display)
}

fn choose_config(display: EglDisplay, attribs: &[EglInt]) -> Option<EglConfig> {
    let mut config: EglConfig = std::ptr::null_mut();
    let mut num_configs: c_int = 0;
    // SAFETY: `attribs` is `EGL_NONE`-terminated and `config` has capacity 1.
    let chose =
        unsafe { eglChooseConfig(display, attribs.as_ptr(), &mut config, 1, &mut num_configs) };
    (chose != EGL_FALSE && num_configs >= 1 && !config.is_null()).then_some(config)
}

fn choose_recordable_config(display: EglDisplay) -> Result<EglConfig, String> {
    // Never combine `EGL_PBUFFER_BIT` with `EGL_RECORDABLE_ANDROID` (returns 0 configs on Adreno/Mali).
    let recordable_attribs: [EglInt; 15] = [
        EGL_SURFACE_TYPE,
        EGL_WINDOW_BIT,
        EGL_RENDERABLE_TYPE,
        EGL_OPENGL_ES3_BIT,
        EGL_RED_SIZE,
        8,
        EGL_GREEN_SIZE,
        8,
        EGL_BLUE_SIZE,
        8,
        EGL_ALPHA_SIZE,
        8,
        EGL_RECORDABLE_ANDROID,
        EGL_TRUE as EglInt,
        EGL_NONE,
    ];
    if let Some(cfg) = choose_config(display, &recordable_attribs) {
        return Ok(cfg);
    }

    let fallback_attribs: [EglInt; 13] = [
        EGL_SURFACE_TYPE,
        EGL_WINDOW_BIT,
        EGL_RENDERABLE_TYPE,
        EGL_OPENGL_ES3_BIT,
        EGL_RED_SIZE,
        8,
        EGL_GREEN_SIZE,
        8,
        EGL_BLUE_SIZE,
        8,
        EGL_ALPHA_SIZE,
        8,
        EGL_NONE,
    ];
    choose_config(display, &fallback_attribs).ok_or_else(|| {
        format!(
            "no RGBA8 ES3 window EGLConfig available (eglError=0x{:x})",
            egl_err()
        )
    })
}

fn bind_initial_context(
    display: EglDisplay,
    context: EglContext,
) -> Result<(EglSurface, bool), String> {
    // SAFETY: `display` was initialized via `eglInitialize` by the caller.
    if unsafe { has_egl_extension(display, "EGL_KHR_surfaceless_context") } {
        // SAFETY: `EGL_KHR_surfaceless_context` permits binding `EGL_NO_SURFACE`.
        if unsafe { eglMakeCurrent(display, EGL_NO_SURFACE, EGL_NO_SURFACE, context) } != EGL_FALSE
        {
            return Ok((EGL_NO_SURFACE, true));
        }
    }

    let pbuffer_cfg_attribs: [EglInt; 13] = [
        EGL_SURFACE_TYPE,
        EGL_PBUFFER_BIT,
        EGL_RENDERABLE_TYPE,
        EGL_OPENGL_ES3_BIT,
        EGL_RED_SIZE,
        8,
        EGL_GREEN_SIZE,
        8,
        EGL_BLUE_SIZE,
        8,
        EGL_ALPHA_SIZE,
        8,
        EGL_NONE,
    ];
    let pbuffer_cfg = choose_config(display, &pbuffer_cfg_attribs).ok_or_else(|| {
        format!(
            "surfaceless context unsupported and no ES3 pbuffer EGLConfig available (eglError=0x{:x})",
            egl_err()
        )
    })?;
    let pbuffer_attribs: [EglInt; 5] = [EGL_WIDTH, 1, EGL_HEIGHT, 1, EGL_NONE];
    // SAFETY: `display` and `pbuffer_cfg` are valid; `pbuffer_attribs` is `EGL_NONE`-terminated.
    let pbuffer =
        unsafe { eglCreatePbufferSurface(display, pbuffer_cfg, pbuffer_attribs.as_ptr()) };
    if pbuffer == EGL_NO_SURFACE {
        return Err(format!(
            "fallback eglCreatePbufferSurface(1x1) failed (eglError=0x{:x})",
            egl_err()
        ));
    }
    // SAFETY: Binding `context` to the 1x1 fallback pbuffer.
    if unsafe { eglMakeCurrent(display, pbuffer, pbuffer, context) } == EGL_FALSE {
        let err = egl_err();
        // SAFETY: Destroying fallback pbuffer on make_current failure.
        unsafe { eglDestroySurface(display, pbuffer) };
        return Err(format!(
            "eglMakeCurrent(fallback 1x1 pbuffer) failed (eglError=0x{err:x})"
        ));
    }
    Ok((pbuffer, false))
}

fn poll_fd_cpu(fd: BorrowedFd<'_>, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    let raw = fd.as_raw_fd();
    loop {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err(format!(
                "timed out waiting for fence fd {raw} ({}ms)",
                timeout.as_millis()
            ));
        };
        let timeout_ms = remaining.as_millis().clamp(1, i32::MAX as u128) as c_int;
        let mut pfd = libc::pollfd {
            fd: raw,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` is a valid stack `pollfd` with count 1.
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if rc > 0 {
            if (pfd.revents & libc::POLLNVAL) != 0 {
                return Err(format!("poll(fence fd {raw}) failed with POLLNVAL"));
            }
            return Ok(());
        }
        if rc == 0 {
            continue;
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        return Err(format!("poll(fence fd {raw}) failed: {err}"));
    }
}
