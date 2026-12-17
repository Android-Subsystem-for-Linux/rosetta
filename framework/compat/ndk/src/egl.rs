//! API 29 `libEGL.so` / `libGLESv2.so` bindings generated from NDK headers via `bindgen`,
//! plus `eglGetProcAddress`-resolved Khronos/Android extension entry points.

use std::ffi::{CStr, c_int, c_uint, c_void};
use std::sync::OnceLock;

#[allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code,
    reason = "bindgen output from NDK <EGL/egl.h> and <GLES2/gl2.h>"
)]
mod sys {
    include!(concat!(env!("OUT_DIR"), "/egl_gles_sys.rs"));
}

pub use sys::{
    EGL_FALSE, EGL_NATIVE_BUFFER_ANDROID, EGL_SYNC_NATIVE_FENCE_ANDROID, EGL_TRUE, GL_BLEND,
    GL_COLOR_ATTACHMENT0, GL_COLOR_BUFFER_BIT, GL_COMPILE_STATUS, GL_FLOAT, GL_FRAGMENT_SHADER,
    GL_FRAMEBUFFER, GL_FRAMEBUFFER_COMPLETE, GL_LINK_STATUS, GL_ONE, GL_ONE_MINUS_SRC_ALPHA,
    GL_RENDERER, GL_TEXTURE_2D, GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_MAG_FILTER,
    GL_TEXTURE_MIN_FILTER, GL_TEXTURE_WRAP_S, GL_TEXTURE_WRAP_T, GL_TEXTURE0, GL_TRIANGLE_STRIP,
    GL_VENDOR, GL_VERSION, GL_VERTEX_SHADER, eglChooseConfig, eglCreateContext,
    eglCreatePbufferSurface, eglCreateWindowSurface, eglDestroyContext, eglDestroySurface,
    eglGetDisplay, eglGetError, eglGetProcAddress, eglInitialize, eglMakeCurrent, eglQueryString,
    eglSwapBuffers, eglSwapInterval, glActiveTexture, glAttachShader, glBindFramebuffer,
    glBindTexture, glBlendFunc, glCheckFramebufferStatus, glClear, glClearColor, glCompileShader,
    glCreateProgram, glCreateShader, glDeleteFramebuffers, glDeleteProgram, glDeleteShader,
    glDeleteTextures, glDisable, glDisableVertexAttribArray, glDrawArrays, glEnable,
    glEnableVertexAttribArray, glFlush, glFramebufferTexture2D, glGenFramebuffers, glGenTextures,
    glGetAttribLocation, glGetProgramInfoLog, glGetProgramiv, glGetShaderInfoLog, glGetShaderiv,
    glGetString, glGetUniformLocation, glLinkProgram, glShaderSource, glTexParameteri, glUniform1f,
    glUniform1i, glUniform4f, glUseProgram, glVertexAttribPointer, glViewport,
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
pub const EGL_SYNC_NATIVE_FENCE_FD_ANDROID: EglInt =
    sys::EGL_SYNC_NATIVE_FENCE_FD_ANDROID as EglInt;

pub const GL_LINEAR: c_int = sys::GL_LINEAR as c_int;
pub const GL_CLAMP_TO_EDGE: c_int = sys::GL_CLAMP_TO_EDGE as c_int;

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
    pub egl_dup_native_fence_fd: Option<unsafe extern "C" fn(EglDisplay, EglSyncKhr) -> c_int>,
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
                egl_dup_native_fence_fd: non_null_fn(opt_ext(c"eglDupNativeFenceFDANDROID")),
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
