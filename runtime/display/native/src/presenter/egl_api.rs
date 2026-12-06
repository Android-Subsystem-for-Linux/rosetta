//! Dynamically loaded Android native EGL 1.4+ / GLES 2+ extension function table for
//! `NativeEglPresenter` (zero hard symbol dependencies beyond API 26 libc/dlfcn).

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
pub const EGL_OPENGL_ES2_BIT: EglInt = 0x0004;
pub const EGL_OPENGL_ES3_BIT: EglInt = 0x0040;
pub const EGL_CONTEXT_CLIENT_VERSION: EglInt = 0x3098;
pub const EGL_WIDTH: EglInt = 0x3057;
pub const EGL_HEIGHT: EglInt = 0x3056;
pub const EGL_EXTENSIONS: EglInt = 0x3055;
pub const EGL_IMAGE_PRESERVED_KHR: EglInt = 0x30D2;
pub const EGL_NATIVE_BUFFER_ANDROID: c_uint = 0x3140;
pub const EGL_SYNC_NATIVE_FENCE_ANDROID: c_uint = 0x3144;
pub const EGL_SYNC_NATIVE_FENCE_FD_ANDROID: EglInt = 0x3145;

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

pub struct EglApi {
    pub egl_get_display: unsafe extern "C" fn(*mut c_void) -> EglDisplay,
    pub egl_initialize: unsafe extern "C" fn(EglDisplay, *mut EglInt, *mut EglInt) -> EglBoolean,
    pub egl_query_string: unsafe extern "C" fn(EglDisplay, EglInt) -> *const c_char,
    pub egl_choose_config: unsafe extern "C" fn(
        EglDisplay,
        *const EglInt,
        *mut EglConfig,
        EglInt,
        *mut EglInt,
    ) -> EglBoolean,
    pub egl_create_context:
        unsafe extern "C" fn(EglDisplay, EglConfig, EglContext, *const EglInt) -> EglContext,
    pub egl_destroy_context: unsafe extern "C" fn(EglDisplay, EglContext) -> EglBoolean,
    pub egl_create_window_surface:
        unsafe extern "C" fn(EglDisplay, EglConfig, *mut c_void, *const EglInt) -> EglSurface,
    pub egl_create_pbuffer_surface:
        unsafe extern "C" fn(EglDisplay, EglConfig, *const EglInt) -> EglSurface,
    pub egl_destroy_surface: unsafe extern "C" fn(EglDisplay, EglSurface) -> EglBoolean,
    pub egl_make_current:
        unsafe extern "C" fn(EglDisplay, EglSurface, EglSurface, EglContext) -> EglBoolean,
    pub egl_swap_buffers: unsafe extern "C" fn(EglDisplay, EglSurface) -> EglBoolean,
    pub egl_swap_interval: unsafe extern "C" fn(EglDisplay, EglInt) -> EglBoolean,
    pub egl_get_error: unsafe extern "C" fn() -> EglInt,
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

    pub gl_viewport: unsafe extern "C" fn(c_int, c_int, c_int, c_int),
    pub gl_clear_color: unsafe extern "C" fn(f32, f32, f32, f32),
    pub gl_clear: unsafe extern "C" fn(c_uint),
    pub gl_enable: unsafe extern "C" fn(c_uint),
    pub gl_disable: unsafe extern "C" fn(c_uint),
    pub gl_blend_func: unsafe extern "C" fn(c_uint, c_uint),
    pub gl_create_shader: unsafe extern "C" fn(c_uint) -> c_uint,
    pub gl_shader_source: unsafe extern "C" fn(c_uint, c_int, *const *const c_char, *const c_int),
    pub gl_compile_shader: unsafe extern "C" fn(c_uint),
    pub gl_get_shaderiv: unsafe extern "C" fn(c_uint, c_uint, *mut c_int),
    pub gl_get_shader_info_log: unsafe extern "C" fn(c_uint, c_int, *mut c_int, *mut c_char),
    pub gl_delete_shader: unsafe extern "C" fn(c_uint),
    pub gl_create_program: unsafe extern "C" fn() -> c_uint,
    pub gl_attach_shader: unsafe extern "C" fn(c_uint, c_uint),
    pub gl_link_program: unsafe extern "C" fn(c_uint),
    pub gl_get_programiv: unsafe extern "C" fn(c_uint, c_uint, *mut c_int),
    pub gl_get_program_info_log: unsafe extern "C" fn(c_uint, c_int, *mut c_int, *mut c_char),
    pub gl_delete_program: unsafe extern "C" fn(c_uint),
    pub gl_use_program: unsafe extern "C" fn(c_uint),
    pub gl_get_uniform_location: unsafe extern "C" fn(c_uint, *const c_char) -> c_int,
    pub gl_get_attrib_location: unsafe extern "C" fn(c_uint, *const c_char) -> c_int,
    pub gl_uniform1i: unsafe extern "C" fn(c_int, c_int),
    pub gl_uniform1f: unsafe extern "C" fn(c_int, f32),
    pub gl_uniform4f: unsafe extern "C" fn(c_int, f32, f32, f32, f32),
    pub gl_enable_vertex_attrib_array: unsafe extern "C" fn(c_uint),
    pub gl_disable_vertex_attrib_array: unsafe extern "C" fn(c_uint),
    pub gl_vertex_attrib_pointer:
        unsafe extern "C" fn(c_uint, c_int, c_uint, u8, c_int, *const c_void),
    pub gl_active_texture: unsafe extern "C" fn(c_uint),
    pub gl_gen_textures: unsafe extern "C" fn(c_int, *mut c_uint),
    pub gl_bind_texture: unsafe extern "C" fn(c_uint, c_uint),
    pub gl_delete_textures: unsafe extern "C" fn(c_int, *const c_uint),
    pub gl_tex_parameteri: unsafe extern "C" fn(c_uint, c_uint, c_int),
    pub gl_egl_image_target_texture_2d_oes: unsafe extern "C" fn(c_uint, *mut c_void),
    pub gl_draw_arrays: unsafe extern "C" fn(c_uint, c_int, c_int),
    pub gl_flush: unsafe extern "C" fn(),
    pub gl_gen_framebuffers: unsafe extern "C" fn(c_int, *mut c_uint),
    pub gl_bind_framebuffer: unsafe extern "C" fn(c_uint, c_uint),
    pub gl_framebuffer_texture_2d: unsafe extern "C" fn(c_uint, c_uint, c_uint, c_uint, c_int),
    pub gl_check_framebuffer_status: unsafe extern "C" fn(c_uint) -> c_uint,
    pub gl_delete_framebuffers: unsafe extern "C" fn(c_int, *const c_uint),
}

// SAFETY: `EglApi` stores only immutable function pointers resolved from process-lifetime system libs.
unsafe impl Send for EglApi {}
// SAFETY: Function pointers are immutable after `OnceLock` initialization.
unsafe impl Sync for EglApi {}

type EglGetProcAddressFn = unsafe extern "C" fn(*const c_char) -> *mut c_void;

impl EglApi {
    pub fn load() -> Result<&'static Self, String> {
        static API: OnceLock<Result<EglApi, String>> = OnceLock::new();
        API.get_or_init(Self::load_inner)
            .as_ref()
            .map_err(Clone::clone)
    }

    fn load_inner() -> Result<Self, String> {
        // SAFETY: Opening Android's system `libEGL.so` and `libGLESv2.so` for process lifetime.
        let lib_egl =
            unsafe { libc::dlopen(c"libEGL.so".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if lib_egl.is_null() {
            return Err("dlopen(libEGL.so) failed".into());
        }
        // SAFETY: Opening Android's system `libGLESv2.so` for process lifetime.
        let lib_gles =
            unsafe { libc::dlopen(c"libGLESv2.so".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if lib_gles.is_null() {
            return Err("dlopen(libGLESv2.so) failed".into());
        }

        let get_proc: EglGetProcAddressFn = load_sym(lib_egl, c"eglGetProcAddress")?;

        let opt_ext = |name: &CStr| -> *mut c_void {
            // SAFETY: `get_proc` is a valid `eglGetProcAddress` pointer and `name` is NUL-terminated.
            let p = unsafe { get_proc(name.as_ptr()) };
            if !p.is_null() {
                p
            } else {
                // SAFETY: `lib_egl` is a valid `dlopen` handle.
                unsafe { libc::dlsym(lib_egl, name.as_ptr()) }
            }
        };

        let req_ext = |name: &CStr| -> Result<*mut c_void, String> {
            let p = opt_ext(name);
            if p.is_null() {
                Err(format!("missing EGL/GLES extension symbol {:?}", name))
            } else {
                Ok(p)
            }
        };

        let opt_gles_ext = |name: &CStr| -> Result<*mut c_void, String> {
            // SAFETY: `get_proc` is valid `eglGetProcAddress`.
            let p = unsafe { get_proc(name.as_ptr()) };
            if !p.is_null() {
                return Ok(p);
            }
            // SAFETY: `lib_gles` is a valid `dlopen` handle.
            let p2 = unsafe { libc::dlsym(lib_gles, name.as_ptr()) };
            if p2.is_null() {
                Err(format!("missing GLES symbol {:?}", name))
            } else {
                Ok(p2)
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
                egl_get_display: load_sym(lib_egl, c"eglGetDisplay")?,
                egl_initialize: load_sym(lib_egl, c"eglInitialize")?,
                egl_query_string: load_sym(lib_egl, c"eglQueryString")?,
                egl_choose_config: load_sym(lib_egl, c"eglChooseConfig")?,
                egl_create_context: load_sym(lib_egl, c"eglCreateContext")?,
                egl_destroy_context: load_sym(lib_egl, c"eglDestroyContext")?,
                egl_create_window_surface: load_sym(lib_egl, c"eglCreateWindowSurface")?,
                egl_create_pbuffer_surface: load_sym(lib_egl, c"eglCreatePbufferSurface")?,
                egl_destroy_surface: load_sym(lib_egl, c"eglDestroySurface")?,
                egl_make_current: load_sym(lib_egl, c"eglMakeCurrent")?,
                egl_swap_buffers: load_sym(lib_egl, c"eglSwapBuffers")?,
                egl_swap_interval: load_sym(lib_egl, c"eglSwapInterval")?,
                egl_get_error: load_sym(lib_egl, c"eglGetError")?,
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
                gl_viewport: load_sym(lib_gles, c"glViewport")?,
                gl_clear_color: load_sym(lib_gles, c"glClearColor")?,
                gl_clear: load_sym(lib_gles, c"glClear")?,
                gl_enable: load_sym(lib_gles, c"glEnable")?,
                gl_disable: load_sym(lib_gles, c"glDisable")?,
                gl_blend_func: load_sym(lib_gles, c"glBlendFunc")?,
                gl_create_shader: load_sym(lib_gles, c"glCreateShader")?,
                gl_shader_source: load_sym(lib_gles, c"glShaderSource")?,
                gl_compile_shader: load_sym(lib_gles, c"glCompileShader")?,
                gl_get_shaderiv: load_sym(lib_gles, c"glGetShaderiv")?,
                gl_get_shader_info_log: load_sym(lib_gles, c"glGetShaderInfoLog")?,
                gl_delete_shader: load_sym(lib_gles, c"glDeleteShader")?,
                gl_create_program: load_sym(lib_gles, c"glCreateProgram")?,
                gl_attach_shader: load_sym(lib_gles, c"glAttachShader")?,
                gl_link_program: load_sym(lib_gles, c"glLinkProgram")?,
                gl_get_programiv: load_sym(lib_gles, c"glGetProgramiv")?,
                gl_get_program_info_log: load_sym(lib_gles, c"glGetProgramInfoLog")?,
                gl_delete_program: load_sym(lib_gles, c"glDeleteProgram")?,
                gl_use_program: load_sym(lib_gles, c"glUseProgram")?,
                gl_get_uniform_location: load_sym(lib_gles, c"glGetUniformLocation")?,
                gl_get_attrib_location: load_sym(lib_gles, c"glGetAttribLocation")?,
                gl_uniform1i: load_sym(lib_gles, c"glUniform1i")?,
                gl_uniform1f: load_sym(lib_gles, c"glUniform1f")?,
                gl_uniform4f: load_sym(lib_gles, c"glUniform4f")?,
                gl_enable_vertex_attrib_array: load_sym(lib_gles, c"glEnableVertexAttribArray")?,
                gl_disable_vertex_attrib_array: load_sym(lib_gles, c"glDisableVertexAttribArray")?,
                gl_vertex_attrib_pointer: load_sym(lib_gles, c"glVertexAttribPointer")?,
                gl_active_texture: load_sym(lib_gles, c"glActiveTexture")?,
                gl_gen_textures: load_sym(lib_gles, c"glGenTextures")?,
                gl_bind_texture: load_sym(lib_gles, c"glBindTexture")?,
                gl_delete_textures: load_sym(lib_gles, c"glDeleteTextures")?,
                gl_tex_parameteri: load_sym(lib_gles, c"glTexParameteri")?,
                gl_egl_image_target_texture_2d_oes: ptr_to_fn(opt_gles_ext(
                    c"glEGLImageTargetTexture2DOES",
                )?),
                gl_draw_arrays: load_sym(lib_gles, c"glDrawArrays")?,
                gl_flush: load_sym(lib_gles, c"glFlush")?,
                gl_gen_framebuffers: load_sym(lib_gles, c"glGenFramebuffers")?,
                gl_bind_framebuffer: load_sym(lib_gles, c"glBindFramebuffer")?,
                gl_framebuffer_texture_2d: load_sym(lib_gles, c"glFramebufferTexture2D")?,
                gl_check_framebuffer_status: load_sym(lib_gles, c"glCheckFramebufferStatus")?,
                gl_delete_framebuffers: load_sym(lib_gles, c"glDeleteFramebuffers")?,
            })
        }
    }
}

unsafe fn ptr_to_fn<T: Copy>(p: *mut c_void) -> T {
    // SAFETY: Caller verified `p` is non-null and its C ABI signature matches `T`.
    unsafe { std::mem::transmute_copy(&p) }
}

fn load_sym<T: Copy>(lib: *mut c_void, name: &CStr) -> Result<T, String> {
    // SAFETY: `lib` is a valid `dlopen` handle and `name` is NUL-terminated.
    let p = unsafe { libc::dlsym(lib, name.as_ptr()) };
    if p.is_null() {
        return Err(format!("dlsym({name:?}) returned null"));
    }
    // SAFETY: Caller supplies the exact matching `unsafe extern "C" fn` type `T`.
    Ok(unsafe { std::mem::transmute_copy(&p) })
}

unsafe fn non_null_fn<T: Copy>(p: *mut c_void) -> Option<T> {
    if p.is_null() {
        None
    } else {
        // SAFETY: Caller verified the symbol name matches `T`.
        Some(unsafe { std::mem::transmute_copy(&p) })
    }
}
