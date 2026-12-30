//! API 29 `libEGL.so` / `libGLESv3.so` bindings generated from NDK headers via `bindgen`,
//! plus `eglGetProcAddress`-resolved Khronos/Android extension entry points and RAII context wrappers.

mod ahb_fence;
mod recordable;

use std::ffi::{CStr, c_int, c_uint, c_void};
use std::sync::OnceLock;

pub use ahb_fence::{
    DEFAULT_FENCE_FALLBACK_TIMEOUT, EglNativeFence, create_egl_image_from_ahb,
    create_native_fence_fd, destroy_egl_image, wait_native_fence_fd,
};
pub use recordable::EglRecordableContext;

#[allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code,
    reason = "bindgen output from NDK <EGL/egl.h>, <EGL/eglext.h>, <GLES3/gl3.h>, and <GLES2/gl2ext.h>"
)]
mod sys {
    include!(concat!(env!("OUT_DIR"), "/egl_gles_sys.rs"));
}

pub use sys::{
    EGL_FALSE, EGL_KHR_surfaceless_context, EGL_NATIVE_BUFFER_ANDROID,
    EGL_NO_NATIVE_FENCE_FD_ANDROID, EGL_SYNC_NATIVE_FENCE_ANDROID, EGL_TRUE, GL_BLEND,
    GL_COLOR_ATTACHMENT0, GL_COLOR_BUFFER_BIT, GL_COMPILE_STATUS, GL_FLOAT, GL_FRAGMENT_SHADER,
    GL_FRAMEBUFFER, GL_FRAMEBUFFER_COMPLETE, GL_LINK_STATUS, GL_NO_ERROR, GL_ONE,
    GL_ONE_MINUS_SRC_ALPHA, GL_R8, GL_RED, GL_RENDERER, GL_RG, GL_RG8, GL_RGBA, GL_TEXTURE_2D,
    GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_MAG_FILTER, GL_TEXTURE_MIN_FILTER, GL_TEXTURE_WRAP_S,
    GL_TEXTURE_WRAP_T, GL_TEXTURE0, GL_TEXTURE1, GL_TRIANGLE_STRIP, GL_TRIANGLES,
    GL_UNPACK_ALIGNMENT, GL_UNPACK_ROW_LENGTH, GL_UNSIGNED_BYTE, GL_VENDOR, GL_VERSION,
    GL_VERTEX_SHADER, GLeglImageOES, PFNEGLCLIENTWAITSYNCKHRPROC, PFNEGLCREATEIMAGEKHRPROC,
    PFNEGLCREATESYNCKHRPROC, PFNEGLDESTROYIMAGEKHRPROC, PFNEGLDESTROYSYNCKHRPROC,
    PFNEGLDUPNATIVEFENCEFDANDROIDPROC, PFNEGLGETNATIVECLIENTBUFFERANDROIDPROC,
    PFNEGLPRESENTATIONTIMEANDROIDPROC, PFNEGLSWAPBUFFERSWITHDAMAGEKHRPROC, PFNEGLWAITSYNCKHRPROC,
    PFNGLEGLIMAGETARGETTEXTURE2DOESPROC, eglChooseConfig, eglCreateContext,
    eglCreatePbufferSurface, eglCreateWindowSurface, eglDestroyContext, eglDestroySurface,
    eglGetDisplay, eglGetError, eglGetProcAddress, eglInitialize, eglMakeCurrent, eglQueryString,
    eglSwapBuffers, eglSwapInterval, glActiveTexture, glAttachShader, glBindFramebuffer,
    glBindTexture, glBindVertexArray, glBlendFunc, glCheckFramebufferStatus, glClear, glClearColor,
    glCompileShader, glCreateProgram, glCreateShader, glDeleteFramebuffers, glDeleteProgram,
    glDeleteShader, glDeleteTextures, glDeleteVertexArrays, glDisable, glDisableVertexAttribArray,
    glDrawArrays, glEGLImageTargetTexture2DOES, glEnable, glEnableVertexAttribArray, glFinish,
    glFlush, glFramebufferTexture2D, glGenFramebuffers, glGenTextures, glGenVertexArrays,
    glGetAttribLocation, glGetError, glGetProgramInfoLog, glGetProgramiv, glGetShaderInfoLog,
    glGetShaderiv, glGetString, glGetUniformLocation, glLinkProgram, glPixelStorei, glShaderSource,
    glTexImage2D, glTexParameteri, glTexSubImage2D, glUniform1f, glUniform1i, glUniform4f,
    glUniformMatrix4fv, glUseProgram, glVertexAttribPointer, glViewport,
};

pub type EglDisplay = sys::EGLDisplay;
pub type EglConfig = sys::EGLConfig;
pub type EglContext = sys::EGLContext;
pub type EglSurface = sys::EGLSurface;
pub type EglImageKhr = sys::EGLImageKHR;
pub type EglSyncKhr = sys::EGLSyncKHR;
pub type EglClientBuffer = sys::EGLClientBuffer;
pub type EglBoolean = sys::EGLBoolean;
pub type EglInt = sys::EGLint;
pub type EglNsecsAndroid = sys::EGLnsecsANDROID;
pub type EglTimeKhr = sys::EGLTimeKHR;

pub const EGL_NO_DISPLAY: EglDisplay = std::ptr::null_mut();
pub const EGL_NO_CONTEXT: EglContext = std::ptr::null_mut();
pub const EGL_NO_SURFACE: EglSurface = std::ptr::null_mut();
pub const EGL_NO_IMAGE_KHR: EglImageKhr = std::ptr::null_mut();
pub const EGL_NO_SYNC_KHR: EglSyncKhr = std::ptr::null_mut();
pub const EGL_DEFAULT_DISPLAY: sys::EGLNativeDisplayType = std::ptr::null_mut();

pub const EGL_NONE: EglInt = sys::EGL_NONE as EglInt;
pub const EGL_RED_SIZE: EglInt = sys::EGL_RED_SIZE as EglInt;
pub const EGL_GREEN_SIZE: EglInt = sys::EGL_GREEN_SIZE as EglInt;
pub const EGL_BLUE_SIZE: EglInt = sys::EGL_BLUE_SIZE as EglInt;
pub const EGL_ALPHA_SIZE: EglInt = sys::EGL_ALPHA_SIZE as EglInt;
pub const EGL_SURFACE_TYPE: EglInt = sys::EGL_SURFACE_TYPE as EglInt;
pub const EGL_RENDERABLE_TYPE: EglInt = sys::EGL_RENDERABLE_TYPE as EglInt;
pub const EGL_PBUFFER_BIT: EglInt = sys::EGL_PBUFFER_BIT as EglInt;
pub const EGL_WINDOW_BIT: EglInt = sys::EGL_WINDOW_BIT as EglInt;
pub const EGL_OPENGL_ES3_BIT: EglInt = sys::EGL_OPENGL_ES3_BIT as EglInt;
pub const EGL_CONTEXT_CLIENT_VERSION: EglInt = sys::EGL_CONTEXT_CLIENT_VERSION as EglInt;
pub const EGL_WIDTH: EglInt = sys::EGL_WIDTH as EglInt;
pub const EGL_HEIGHT: EglInt = sys::EGL_HEIGHT as EglInt;
pub const EGL_EXTENSIONS: EglInt = sys::EGL_EXTENSIONS as EglInt;
pub const EGL_IMAGE_PRESERVED_KHR: EglInt = sys::EGL_IMAGE_PRESERVED_KHR as EglInt;
pub const EGL_RECORDABLE_ANDROID: EglInt = sys::EGL_RECORDABLE_ANDROID as EglInt;
pub const EGL_SYNC_NATIVE_FENCE_FD_ANDROID: EglInt =
    sys::EGL_SYNC_NATIVE_FENCE_FD_ANDROID as EglInt;
pub const EGL_SYNC_FLUSH_COMMANDS_BIT_KHR: EglInt = sys::EGL_SYNC_FLUSH_COMMANDS_BIT_KHR as EglInt;
pub const EGL_FOREVER_KHR: EglTimeKhr = sys::ASL_EGL_FOREVER_KHR;
pub const EGL_CONDITION_SATISFIED_KHR: EglInt = sys::EGL_CONDITION_SATISFIED_KHR as EglInt;

pub const GL_LINEAR: c_int = sys::GL_LINEAR as c_int;
pub const GL_NEAREST: c_int = sys::GL_NEAREST as c_int;
pub const GL_CLAMP_TO_EDGE: c_int = sys::GL_CLAMP_TO_EDGE as c_int;

pub fn egl_err() -> EglInt {
    // SAFETY: `eglGetError` has no preconditions.
    unsafe { eglGetError() }
}

/// Returns `true` if `display` advertises EGL extension token `ext`.
///
/// # Safety
/// `display` must be an initialized `EGLDisplay` (or `EGL_NO_DISPLAY` for client extensions).
pub unsafe fn has_egl_extension(display: EglDisplay, ext: &str) -> bool {
    // SAFETY: Caller guarantees `display` is valid for `eglQueryString`.
    let ptr = unsafe { eglQueryString(display, EGL_EXTENSIONS) };
    if ptr.is_null() {
        return false;
    }
    // SAFETY: `eglQueryString` returns a static NUL-terminated string.
    let exts = unsafe { CStr::from_ptr(ptr) }.to_string_lossy();
    exts.split_whitespace().any(|tok| tok == ext)
}

/// Owned RGBA8 OpenGL ES 3.x EGL context bound to a 1x1 pbuffer on `EGL_DEFAULT_DISPLAY`.
///
/// Destroying this guard unbinds and destroys only its private pbuffer and context — it
/// intentionally never calls `eglTerminate(EGL_DEFAULT_DISPLAY)` so shared process display
/// users such as `libgfxstream_backend.so` stay intact.
pub struct EglPbufferContext {
    display: EglDisplay,
    config: EglConfig,
    context: EglContext,
    pbuffer: EglSurface,
}

pub(super) fn init_default_display() -> Result<EglDisplay, String> {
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

pub(super) fn choose_config(display: EglDisplay, attribs: &[EglInt]) -> Option<EglConfig> {
    let mut config: EglConfig = std::ptr::null_mut();
    let mut num_configs: c_int = 0;
    // SAFETY: `attribs` is `EGL_NONE`-terminated and `config` has capacity 1.
    let chose =
        unsafe { eglChooseConfig(display, attribs.as_ptr(), &mut config, 1, &mut num_configs) };
    (chose != EGL_FALSE && num_configs >= 1 && !config.is_null()).then_some(config)
}

impl EglPbufferContext {
    pub fn new(surface_type: EglInt) -> Result<Self, String> {
        let display = init_default_display()?;
        let config_attribs: [EglInt; 13] = [
            EGL_SURFACE_TYPE,
            surface_type,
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
        let config = choose_config(display, &config_attribs).ok_or_else(|| {
            format!(
                "host GPU does not expose an RGBA8 OpenGL ES 3.x EGLConfig (eglError=0x{:x})",
                egl_err()
            )
        })?;

        let pbuffer_attribs: [EglInt; 5] = [EGL_WIDTH, 1, EGL_HEIGHT, 1, EGL_NONE];
        // SAFETY: `display` and `config` are valid; `pbuffer_attribs` is `EGL_NONE`-terminated.
        let pbuffer = unsafe { eglCreatePbufferSurface(display, config, pbuffer_attribs.as_ptr()) };
        if pbuffer == EGL_NO_SURFACE {
            return Err(format!(
                "eglCreatePbufferSurface failed (eglError=0x{:x})",
                egl_err()
            ));
        }

        let ctx_attribs: [EglInt; 3] = [EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE];
        // SAFETY: `display` and `config` are valid; `ctx_attribs` is `EGL_NONE`-terminated.
        let context =
            unsafe { eglCreateContext(display, config, EGL_NO_CONTEXT, ctx_attribs.as_ptr()) };
        if context == EGL_NO_CONTEXT {
            let err = egl_err();
            // SAFETY: Cleaning up freshly created `pbuffer` on context creation failure.
            unsafe { eglDestroySurface(display, pbuffer) };
            return Err(format!("eglCreateContext(ES3) failed (eglError=0x{err:x})"));
        }

        let guard = Self {
            display,
            config,
            context,
            pbuffer,
        };
        guard.make_current(pbuffer)?;
        Ok(guard)
    }

    pub fn display(&self) -> EglDisplay {
        self.display
    }

    pub fn config(&self) -> EglConfig {
        self.config
    }

    pub fn pbuffer(&self) -> EglSurface {
        self.pbuffer
    }

    pub fn make_current(&self, surface: EglSurface) -> Result<(), String> {
        let target = if surface != EGL_NO_SURFACE {
            surface
        } else {
            self.pbuffer
        };
        // SAFETY: `self.context` and `target` belong to `self.display`.
        if unsafe { eglMakeCurrent(self.display, target, target, self.context) } == EGL_FALSE {
            return Err(format!(
                "eglMakeCurrent failed (eglError=0x{:x})",
                egl_err()
            ));
        }
        Ok(())
    }
}

impl Drop for EglPbufferContext {
    fn drop(&mut self) {
        // SAFETY: Unbind and destroy our private pbuffer and context; never terminate `self.display`.
        unsafe {
            eglMakeCurrent(self.display, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
            eglDestroySurface(self.display, self.pbuffer);
            eglDestroyContext(self.display, self.context);
        }
    }
}

pub struct EglApi {
    pub egl_create_image_khr: unsafe extern "C" fn(
        EglDisplay,
        EglContext,
        c_uint,
        EglClientBuffer,
        *const EglInt,
    ) -> EglImageKhr,
    pub egl_destroy_image_khr: unsafe extern "C" fn(EglDisplay, EglImageKhr) -> EglBoolean,
    pub egl_get_native_client_buffer: unsafe extern "C" fn(*const c_void) -> EglClientBuffer,
    pub egl_create_sync_khr:
        Option<unsafe extern "C" fn(EglDisplay, c_uint, *const EglInt) -> EglSyncKhr>,
    pub egl_destroy_sync_khr: Option<unsafe extern "C" fn(EglDisplay, EglSyncKhr) -> EglBoolean>,
    pub egl_wait_sync_khr: Option<unsafe extern "C" fn(EglDisplay, EglSyncKhr, EglInt) -> EglInt>,
    pub egl_client_wait_sync_khr: PFNEGLCLIENTWAITSYNCKHRPROC,
    pub egl_dup_native_fence_fd: Option<unsafe extern "C" fn(EglDisplay, EglSyncKhr) -> c_int>,
    pub egl_presentation_time_android: PFNEGLPRESENTATIONTIMEANDROIDPROC,
    pub egl_swap_buffers_with_damage_khr:
        Option<unsafe extern "C" fn(EglDisplay, EglSurface, *const EglInt, EglInt) -> EglBoolean>,
    pub gl_egl_image_target_texture_2d_oes: unsafe extern "C" fn(c_uint, *mut c_void),
}

// SAFETY: `EglApi` stores only immutable function pointers resolved from process-lifetime system libs.
unsafe impl Send for EglApi {}
// SAFETY: Function pointers are immutable after `OnceLock` initialization.
unsafe impl Sync for EglApi {}

impl EglApi {
    pub fn load() -> Result<&'static Self, String> {
        static API: OnceLock<Result<EglApi, String>> = OnceLock::new();
        API.get_or_init(Self::load_inner)
            .as_ref()
            .map_err(Clone::clone)
    }

    fn load_inner() -> Result<Self, String> {
        let opt_ext = |name: &CStr| -> *mut c_void {
            // SAFETY: `name` is NUL-terminated; `eglGetProcAddress` is linked from `libEGL.so`.
            unsafe { eglGetProcAddress(name.as_ptr()) }
                .map_or(std::ptr::null_mut(), |f| f as *mut c_void)
        };
        let req_ext = |name: &CStr| -> Result<*mut c_void, String> {
            let p = opt_ext(name);
            if p.is_null() {
                Err(format!("missing EGL/GLES extension symbol {name:?}"))
            } else {
                Ok(p)
            }
        };

        // SAFETY: Each symbol pointer is resolved against the exact C ABI signature from Khronos/NDK.
        unsafe {
            let swap_dmg = {
                let p = opt_ext(c"eglSwapBuffersWithDamageKHR");
                if !p.is_null() {
                    non_null_fn(p)
                } else {
                    non_null_fn(opt_ext(c"eglSwapBuffersWithDamageEXT"))
                }
            };
            Ok(Self {
                egl_create_image_khr: ptr_to_fn(req_ext(c"eglCreateImageKHR")?),
                egl_destroy_image_khr: ptr_to_fn(req_ext(c"eglDestroyImageKHR")?),
                egl_get_native_client_buffer: ptr_to_fn(req_ext(
                    c"eglGetNativeClientBufferANDROID",
                )?),
                egl_create_sync_khr: non_null_fn(opt_ext(c"eglCreateSyncKHR")),
                egl_destroy_sync_khr: non_null_fn(opt_ext(c"eglDestroySyncKHR")),
                egl_wait_sync_khr: non_null_fn(opt_ext(c"eglWaitSyncKHR")),
                egl_client_wait_sync_khr: non_null_fn(opt_ext(c"eglClientWaitSyncKHR")),
                egl_dup_native_fence_fd: non_null_fn(opt_ext(c"eglDupNativeFenceFDANDROID")),
                egl_presentation_time_android: non_null_fn(opt_ext(c"eglPresentationTimeANDROID")),
                egl_swap_buffers_with_damage_khr: swap_dmg,
                gl_egl_image_target_texture_2d_oes: ptr_to_fn(req_ext(
                    c"glEGLImageTargetTexture2DOES",
                )?),
            })
        }
    }
}

unsafe fn ptr_to_fn<T: Copy>(p: *mut c_void) -> T {
    // SAFETY: Caller verified `p` is non-null and its C ABI signature matches `T`.
    unsafe { std::mem::transmute_copy(&p) }
}

unsafe fn non_null_fn<T: Copy>(p: *mut c_void) -> Option<T> {
    if p.is_null() {
        None
    } else {
        // SAFETY: Caller verified the symbol name matches `T`.
        Some(unsafe { std::mem::transmute_copy(&p) })
    }
}
