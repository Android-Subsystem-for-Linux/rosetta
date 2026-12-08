//! Hardware EGL/GLES capability probe run before initializing gfxstream.
//! Verifies that the device exposes hardware-accelerated OpenGL ES >= 3.2.

mod vulkan;

pub use vulkan::{CustomVulkanDriver, VulkanDeviceInfo, probe_hardware_vulkan};

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};

use crate::bridge::GpuDeviceInfo;
use crate::pixel::{is_software_renderer, parse_gles_version};

type EglDisplay = *mut c_void;
type EglConfig = *mut c_void;
type EglSurface = *mut c_void;
type EglContext = *mut c_void;
type EglInt = i32;
type EglBoolean = u32;

const EGL_FALSE: EglBoolean = 0;
const EGL_NONE: EglInt = 0x3038;
const EGL_RED_SIZE: EglInt = 0x3024;
const EGL_GREEN_SIZE: EglInt = 0x3023;
const EGL_BLUE_SIZE: EglInt = 0x3022;
const EGL_ALPHA_SIZE: EglInt = 0x3021;
const EGL_SURFACE_TYPE: EglInt = 0x3033;
const EGL_PBUFFER_BIT: EglInt = 0x0001;
const EGL_RENDERABLE_TYPE: EglInt = 0x3040;
const EGL_OPENGL_ES3_BIT: EglInt = 0x0040;
const EGL_WIDTH: EglInt = 0x3057;
const EGL_HEIGHT: EglInt = 0x3056;
const EGL_CONTEXT_CLIENT_VERSION: EglInt = 0x3098;

const GL_VENDOR: c_uint = 0x1F00;
const GL_RENDERER: c_uint = 0x1F01;
const GL_VERSION: c_uint = 0x1F02;

unsafe extern "C" {
    fn eglGetDisplay(display_id: *mut c_void) -> EglDisplay;
    fn eglInitialize(dpy: EglDisplay, major: *mut EglInt, minor: *mut EglInt) -> EglBoolean;
    fn eglChooseConfig(
        dpy: EglDisplay,
        attrib_list: *const EglInt,
        configs: *mut EglConfig,
        config_size: EglInt,
        num_config: *mut EglInt,
    ) -> EglBoolean;
    fn eglCreatePbufferSurface(
        dpy: EglDisplay,
        config: EglConfig,
        attrib_list: *const EglInt,
    ) -> EglSurface;
    fn eglCreateContext(
        dpy: EglDisplay,
        config: EglConfig,
        share_context: EglContext,
        attrib_list: *const EglInt,
    ) -> EglContext;
    fn eglMakeCurrent(
        dpy: EglDisplay,
        draw: EglSurface,
        read: EglSurface,
        ctx: EglContext,
    ) -> EglBoolean;
    fn eglDestroySurface(dpy: EglDisplay, surface: EglSurface) -> EglBoolean;
    fn eglDestroyContext(dpy: EglDisplay, ctx: EglContext) -> EglBoolean;
    fn eglGetError() -> EglInt;
    fn glGetString(name: c_uint) -> *const c_char;
}

fn read_gl_string(name: c_uint) -> String {
    // SAFETY: Caller has a current EGL/GLES context on this thread.
    let ptr = unsafe { glGetString(name) };
    if ptr.is_null() {
        String::new()
    } else {
        // SAFETY: `glGetString` returns a static null-terminated UTF-8/ASCII string.
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }
}

/// Probes Android's default EGL display for hardware OpenGL ES >= 3.2 support.
/// Intentionally keeps `EGL_DEFAULT_DISPLAY` initialized for gfxstream reuse in this process.
pub fn probe_hardware_gles32() -> Result<GpuDeviceInfo, String> {
    // SAFETY: `EGL_DEFAULT_DISPLAY` (null) is valid on Android libEGL.so.
    let dpy = unsafe { eglGetDisplay(std::ptr::null_mut()) };
    if dpy.is_null() {
        return Err("eglGetDisplay(EGL_DEFAULT_DISPLAY) returned EGL_NO_DISPLAY".into());
    }

    let mut egl_major: EglInt = 0;
    let mut egl_minor: EglInt = 0;
    // SAFETY: `dpy` is non-null and output pointers are valid stack locals.
    if unsafe { eglInitialize(dpy, &mut egl_major, &mut egl_minor) } == EGL_FALSE {
        // SAFETY: Querying thread-local EGL error code.
        let err = unsafe { eglGetError() };
        return Err(format!("eglInitialize failed (eglError=0x{err:x})"));
    }

    let config_attribs: [EglInt; 13] = [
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
    let mut config: EglConfig = std::ptr::null_mut();
    let mut num_configs: c_int = 0;
    // SAFETY: `config_attribs` is EGL_NONE-terminated and `config` has capacity 1.
    let chose = unsafe {
        eglChooseConfig(
            dpy,
            config_attribs.as_ptr(),
            &mut config,
            1,
            &mut num_configs,
        )
    };
    if chose == EGL_FALSE || num_configs < 1 || config.is_null() {
        return Err("host GPU does not expose an RGBA8 OpenGL ES 3.x EGLConfig".into());
    }

    let pbuffer_attribs: [EglInt; 5] = [EGL_WIDTH, 1, EGL_HEIGHT, 1, EGL_NONE];
    // SAFETY: `dpy` and `config` are valid; `pbuffer_attribs` is EGL_NONE-terminated.
    let surface = unsafe { eglCreatePbufferSurface(dpy, config, pbuffer_attribs.as_ptr()) };
    if surface.is_null() {
        // SAFETY: Querying thread-local EGL error code.
        let err = unsafe { eglGetError() };
        return Err(format!(
            "eglCreatePbufferSurface failed (eglError=0x{err:x})"
        ));
    }

    let ctx_attribs: [EglInt; 3] = [EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE];
    // SAFETY: `dpy` and `config` are valid; `ctx_attribs` is EGL_NONE-terminated.
    let ctx = unsafe { eglCreateContext(dpy, config, std::ptr::null_mut(), ctx_attribs.as_ptr()) };
    if ctx.is_null() {
        // SAFETY: `surface` was created above on `dpy`.
        unsafe { eglDestroySurface(dpy, surface) };
        // SAFETY: Querying thread-local EGL error code.
        let err = unsafe { eglGetError() };
        return Err(format!("eglCreateContext(ES3) failed (eglError=0x{err:x})"));
    }

    // SAFETY: `dpy`, `surface`, and `ctx` are all valid handles on this display.
    let bound = unsafe { eglMakeCurrent(dpy, surface, surface, ctx) } != EGL_FALSE;
    let result = if !bound {
        // SAFETY: Querying thread-local EGL error code.
        let err = unsafe { eglGetError() };
        Err(format!("eglMakeCurrent failed (eglError=0x{err:x})"))
    } else {
        let info = GpuDeviceInfo {
            vendor: read_gl_string(GL_VENDOR),
            renderer: read_gl_string(GL_RENDERER),
            version: read_gl_string(GL_VERSION),
        };
        validate_gpu_info(info)
    };

    // SAFETY: Unbind before destroying probe context/surface; keep `dpy` alive for gfxstream.
    unsafe {
        eglMakeCurrent(
            dpy,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        eglDestroyContext(dpy, ctx);
        eglDestroySurface(dpy, surface);
    }
    result
}

fn validate_gpu_info(info: GpuDeviceInfo) -> Result<GpuDeviceInfo, String> {
    if is_software_renderer(&info.renderer) {
        return Err(format!(
            "software GLES renderer is not supported for display acceleration: {} / {} ({})",
            info.vendor, info.renderer, info.version
        ));
    }
    let Some((major, minor)) = parse_gles_version(&info.version) else {
        return Err(format!(
            "unrecognized OpenGL ES version string '{}' on {} / {}",
            info.version, info.vendor, info.renderer
        ));
    };
    if (major, minor) < (3, 2) {
        return Err(format!(
            "display acceleration requires OpenGL ES >= 3.2, found {}.{} on {} / {}",
            major, minor, info.vendor, info.renderer
        ));
    }
    Ok(info)
}
