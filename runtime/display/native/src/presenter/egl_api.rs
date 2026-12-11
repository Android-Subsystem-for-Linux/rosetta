//! Direct API 29 `libEGL.so` / `libGLESv2.so` FFI declarations shared by `probe` and
//! `NativeEglPresenter`, plus `eglGetProcAddress`-resolved extension entry points.

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::sync::OnceLock;

pub type EglDisplay = *mut c_void;
pub type EglConfig = *mut c_void;
pub type EglContext = *mut c_void;
pub type EglSurface = *mut c_void;
pub type EglImageKhr = *mut c_void;
pub type EglSyncKhr = *mut c_void;
pub type EglClientBuffer = *mut c_void;
pub type EglBoolean = c_uint;
pub type EglInt = i32;

pub const EGL_FALSE: EglBoolean = 0;
pub const EGL_TRUE: EglBoolean = 1;
pub const EGL_NO_DISPLAY: EglDisplay = std::ptr::null_mut();
pub const EGL_NO_CONTEXT: EglContext = std::ptr::null_mut();
pub const EGL_NO_SURFACE: EglSurface = std::ptr::null_mut();
pub const EGL_NO_IMAGE_KHR: EglImageKhr = std::ptr::null_mut();
pub const EGL_NO_SYNC_KHR: EglSyncKhr = std::ptr::null_mut();
pub const EGL_DEFAULT_DISPLAY: *mut c_void = std::ptr::null_mut();

pub const EGL_NONE: EglInt = 0x3038;
pub const EGL_RED_SIZE: EglInt = 0x3024;
pub const EGL_GREEN_SIZE: EglInt = 0x3023;
pub const EGL_BLUE_SIZE: EglInt = 0x3022;
pub const EGL_ALPHA_SIZE: EglInt = 0x3021;
pub const EGL_SURFACE_TYPE: EglInt = 0x3033;
pub const EGL_RENDERABLE_TYPE: EglInt = 0x3040;
pub const EGL_PBUFFER_BIT: EglInt = 0x0001;
pub const EGL_WINDOW_BIT: EglInt = 0x0004;
pub const EGL_OPENGL_ES3_BIT: EglInt = 0x0040;
pub const EGL_CONTEXT_CLIENT_VERSION: EglInt = 0x3098;
pub const EGL_WIDTH: EglInt = 0x3057;
pub const EGL_HEIGHT: EglInt = 0x3056;
pub const EGL_EXTENSIONS: EglInt = 0x3055;
pub const EGL_IMAGE_PRESERVED_KHR: EglInt = 0x30D2;
pub const EGL_NATIVE_BUFFER_ANDROID: c_uint = 0x3140;
pub const EGL_SYNC_NATIVE_FENCE_ANDROID: c_uint = 0x3144;
pub const EGL_SYNC_NATIVE_FENCE_FD_ANDROID: EglInt = 0x3145;

pub const GL_VENDOR: c_uint = 0x1F00;
pub const GL_RENDERER: c_uint = 0x1F01;
pub const GL_VERSION: c_uint = 0x1F02;
pub const GL_COLOR_BUFFER_BIT: c_uint = 0x4000;
pub const GL_TRIANGLE_STRIP: c_uint = 0x0005;
pub const GL_FLOAT: c_uint = 0x1406;
pub const GL_BLEND: c_uint = 0x0BE2;
pub const GL_ONE: c_uint = 1;
pub const GL_ONE_MINUS_SRC_ALPHA: c_uint = 0x0303;
pub const GL_TEXTURE0: c_uint = 0x84C0;
pub const GL_TEXTURE_2D: c_uint = 0x0DE1;
pub const GL_TEXTURE_EXTERNAL_OES: c_uint = 0x8D65;
pub const GL_TEXTURE_MAG_FILTER: c_uint = 0x2800;
pub const GL_TEXTURE_MIN_FILTER: c_uint = 0x2801;
pub const GL_TEXTURE_WRAP_S: c_uint = 0x2802;
pub const GL_TEXTURE_WRAP_T: c_uint = 0x2803;
pub const GL_LINEAR: c_int = 0x2601;
pub const GL_CLAMP_TO_EDGE: c_int = 0x812F;
pub const GL_VERTEX_SHADER: c_uint = 0x8B31;
pub const GL_FRAGMENT_SHADER: c_uint = 0x8B30;
pub const GL_COMPILE_STATUS: c_uint = 0x8B81;
pub const GL_LINK_STATUS: c_uint = 0x8B82;
pub const GL_FRAMEBUFFER: c_uint = 0x8D40;
pub const GL_COLOR_ATTACHMENT0: c_uint = 0x8CE0;
pub const GL_FRAMEBUFFER_COMPLETE: c_uint = 0x8CD5;

unsafe extern "C" {
    pub fn eglGetDisplay(display_id: *mut c_void) -> EglDisplay;
    pub fn eglInitialize(dpy: EglDisplay, major: *mut EglInt, minor: *mut EglInt) -> EglBoolean;
    pub fn eglQueryString(dpy: EglDisplay, name: EglInt) -> *const c_char;
    pub fn eglChooseConfig(
        dpy: EglDisplay,
        attrib_list: *const EglInt,
        configs: *mut EglConfig,
        config_size: EglInt,
        num_config: *mut EglInt,
    ) -> EglBoolean;
    pub fn eglCreateContext(
        dpy: EglDisplay,
        config: EglConfig,
        share_context: EglContext,
        attrib_list: *const EglInt,
    ) -> EglContext;
    pub fn eglDestroyContext(dpy: EglDisplay, ctx: EglContext) -> EglBoolean;
    pub fn eglCreateWindowSurface(
        dpy: EglDisplay,
        config: EglConfig,
        win: *mut c_void,
        attrib_list: *const EglInt,
    ) -> EglSurface;
    pub fn eglCreatePbufferSurface(
        dpy: EglDisplay,
        config: EglConfig,
        attrib_list: *const EglInt,
    ) -> EglSurface;
    pub fn eglDestroySurface(dpy: EglDisplay, surface: EglSurface) -> EglBoolean;
    pub fn eglMakeCurrent(
        dpy: EglDisplay,
        draw: EglSurface,
        read: EglSurface,
        ctx: EglContext,
    ) -> EglBoolean;
    pub fn eglSwapBuffers(dpy: EglDisplay, surface: EglSurface) -> EglBoolean;
    pub fn eglSwapInterval(dpy: EglDisplay, interval: EglInt) -> EglBoolean;
    pub fn eglGetError() -> EglInt;
    pub fn eglGetProcAddress(procname: *const c_char) -> *mut c_void;

    pub fn glGetString(name: c_uint) -> *const c_char;
    pub fn glViewport(x: c_int, y: c_int, width: c_int, height: c_int);
    pub fn glClearColor(red: f32, green: f32, blue: f32, alpha: f32);
    pub fn glClear(mask: c_uint);
    pub fn glEnable(cap: c_uint);
    pub fn glDisable(cap: c_uint);
    pub fn glBlendFunc(sfactor: c_uint, dfactor: c_uint);
    pub fn glCreateShader(shader_type: c_uint) -> c_uint;
    pub fn glShaderSource(
        shader: c_uint,
        count: c_int,
        string: *const *const c_char,
        length: *const c_int,
    );
    pub fn glCompileShader(shader: c_uint);
    pub fn glGetShaderiv(shader: c_uint, pname: c_uint, params: *mut c_int);
    pub fn glGetShaderInfoLog(
        shader: c_uint,
        max_length: c_int,
        length: *mut c_int,
        info_log: *mut c_char,
    );
    pub fn glDeleteShader(shader: c_uint);
    pub fn glCreateProgram() -> c_uint;
    pub fn glAttachShader(program: c_uint, shader: c_uint);
    pub fn glLinkProgram(program: c_uint);
    pub fn glGetProgramiv(program: c_uint, pname: c_uint, params: *mut c_int);
    pub fn glGetProgramInfoLog(
        program: c_uint,
        max_length: c_int,
        length: *mut c_int,
        info_log: *mut c_char,
    );
    pub fn glDeleteProgram(program: c_uint);
    pub fn glUseProgram(program: c_uint);
    pub fn glGetUniformLocation(program: c_uint, name: *const c_char) -> c_int;
    pub fn glGetAttribLocation(program: c_uint, name: *const c_char) -> c_int;
    pub fn glUniform1i(location: c_int, v0: c_int);
    pub fn glUniform1f(location: c_int, v0: f32);
    pub fn glUniform4f(location: c_int, v0: f32, v1: f32, v2: f32, v3: f32);
    pub fn glEnableVertexAttribArray(index: c_uint);
    pub fn glDisableVertexAttribArray(index: c_uint);
    pub fn glVertexAttribPointer(
        index: c_uint,
        size: c_int,
        ty: c_uint,
        normalized: u8,
        stride: c_int,
        pointer: *const c_void,
    );
    pub fn glActiveTexture(texture: c_uint);
    pub fn glGenTextures(n: c_int, textures: *mut c_uint);
    pub fn glBindTexture(target: c_uint, texture: c_uint);
    pub fn glDeleteTextures(n: c_int, textures: *const c_uint);
    pub fn glTexParameteri(target: c_uint, pname: c_uint, param: c_int);
    pub fn glDrawArrays(mode: c_uint, first: c_int, count: c_int);
    pub fn glFlush();
    pub fn glGenFramebuffers(n: c_int, framebuffers: *mut c_uint);
    pub fn glBindFramebuffer(target: c_uint, framebuffer: c_uint);
    pub fn glFramebufferTexture2D(
        target: c_uint,
        attachment: c_uint,
        textarget: c_uint,
        texture: c_uint,
        level: c_int,
    );
    pub fn glCheckFramebufferStatus(target: c_uint) -> c_uint;
    pub fn glDeleteFramebuffers(n: c_int, framebuffers: *const c_uint);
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
