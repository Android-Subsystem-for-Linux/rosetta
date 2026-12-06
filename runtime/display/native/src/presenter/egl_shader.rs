//! EGL config/context bootstrap, `EGLImageKHR` import helper, and single-pass GLSL ES 1.00
//! external-OES composition shader for `NativeEglPresenter`.

use std::ffi::{CString, c_int, c_uint};
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};

use super::ahb_2d::{
    AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM, AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY,
    AHARDWAREBUFFER_USAGE_GPU_FRAMEBUFFER, AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE,
    AHardwareBufferDesc, OwnedAhb,
};
use super::egl_api::*;

const OFFSCREEN_RING_LEN: usize = 3;

pub struct OffscreenTarget {
    pub ahb: OwnedAhb,
    pub egl_image: EglImageKhr,
    pub gl_tex: c_uint,
    pub fbo: c_uint,
}

#[derive(Default)]
pub struct OffscreenRing {
    targets: Vec<OffscreenTarget>,
    width: i32,
    height: i32,
    next_idx: usize,
}

impl OffscreenRing {
    pub fn clear(&mut self, api: &EglApi, display: EglDisplay, context_current: bool) {
        if context_current {
            for t in self.targets.drain(..) {
                // SAFETY: Context is current; destroying offscreen FBO, texture, and EGLImage.
                unsafe {
                    (api.gl_delete_framebuffers)(1, &t.fbo);
                    (api.gl_delete_textures)(1, &t.gl_tex);
                    (api.egl_destroy_image_khr)(display, t.egl_image);
                }
            }
        } else {
            self.targets.clear();
        }
        self.width = 0;
        self.height = 0;
        self.next_idx = 0;
    }

    pub fn acquire_next(
        &mut self,
        api: &EglApi,
        display: EglDisplay,
        width: i32,
        height: i32,
    ) -> Result<(c_uint, OwnedAhb), String> {
        if self.width != width || self.height != height || self.targets.len() != OFFSCREEN_RING_LEN
        {
            self.clear(api, display, true);
            let mut targets = Vec::with_capacity(OFFSCREEN_RING_LEN);
            for _ in 0..OFFSCREEN_RING_LEN {
                let mut desc = AHardwareBufferDesc {
                    width: width as u32,
                    height: height as u32,
                    layers: 1,
                    format: AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM,
                    usage: AHARDWAREBUFFER_USAGE_GPU_FRAMEBUFFER
                        | AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE
                        | AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY,
                    stride: 0,
                    rfu0: 0,
                    rfu1: 0,
                };
                let ahb = OwnedAhb::allocate(desc)
                    .or_else(|| {
                        desc.usage &= !AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY;
                        OwnedAhb::allocate(desc)
                    })
                    .ok_or_else(|| {
                        format!("allocate offscreen compose AHB {width}x{height} failed")
                    })?;
                let egl_image = create_egl_image_for_ahb(api, display, &ahb)?;
                let mut gl_tex: c_uint = 0;
                let mut fbo: c_uint = 0;
                // SAFETY: Context is current; binding target AHB EGLImage to GL_TEXTURE_2D + FBO.
                unsafe {
                    (api.gl_gen_textures)(1, &mut gl_tex);
                    (api.gl_bind_texture)(GL_TEXTURE_2D, gl_tex);
                    (api.gl_tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
                    (api.gl_tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
                    (api.gl_tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
                    (api.gl_tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
                    (api.gl_egl_image_target_texture_2d_oes)(GL_TEXTURE_2D, egl_image);
                    (api.gl_gen_framebuffers)(1, &mut fbo);
                    (api.gl_bind_framebuffer)(GL_FRAMEBUFFER, fbo);
                    (api.gl_framebuffer_texture_2d)(
                        GL_FRAMEBUFFER,
                        GL_COLOR_ATTACHMENT0,
                        GL_TEXTURE_2D,
                        gl_tex,
                        0,
                    );
                    let status = (api.gl_check_framebuffer_status)(GL_FRAMEBUFFER);
                    (api.gl_bind_framebuffer)(GL_FRAMEBUFFER, 0);
                    (api.gl_bind_texture)(GL_TEXTURE_2D, 0);
                    if status != GL_FRAMEBUFFER_COMPLETE {
                        (api.gl_delete_framebuffers)(1, &fbo);
                        (api.gl_delete_textures)(1, &gl_tex);
                        (api.egl_destroy_image_khr)(display, egl_image);
                        return Err(format!(
                            "offscreen AHB FBO incomplete (status=0x{status:x}) for {width}x{height}"
                        ));
                    }
                }
                targets.push(OffscreenTarget {
                    ahb,
                    egl_image,
                    gl_tex,
                    fbo,
                });
            }
            self.targets = targets;
            self.width = width;
            self.height = height;
            self.next_idx = 0;
        }
        let idx = self.next_idx;
        self.next_idx = (self.next_idx + 1) % self.targets.len();
        Ok((self.targets[idx].fbo, self.targets[idx].ahb.clone_ref()))
    }
}

const VERTEX_SHADER_SRC: &str = "\
attribute vec2 aPos;
attribute vec2 aTex;
varying vec2 vTex;
void main() {
    gl_Position = vec4(aPos, 0.0, 1.0);
    vTex = aTex;
}
";

const FRAGMENT_SHADER_SRC: &str = "\
#extension GL_OES_EGL_image_external : require
precision mediump float;
varying vec2 vTex;
uniform samplerExternalOES uTex;
uniform int uMode;
uniform int uForceOpaque;
uniform int uSwizzleRb;
uniform float uAlpha;
uniform vec4 uColor;
void main() {
    if (uMode == 0) {
        vec4 c = texture2D(uTex, vTex);
        if (uSwizzleRb != 0) {
            c = vec4(c.b, c.g, c.r, c.a);
        }
        if (uForceOpaque != 0) {
            c.a = 1.0;
        }
        gl_FragColor = c * uAlpha;
    } else {
        gl_FragColor = uColor * uAlpha;
    }
}
";

pub struct ShaderProgram {
    pub program: c_uint,
    pub a_pos: c_uint,
    pub a_tex: c_uint,
    pub u_tex: c_int,
    pub u_mode: c_int,
    pub u_force_opaque: c_int,
    pub u_swizzle_rb: c_int,
    pub u_alpha: c_int,
    pub u_color: c_int,
}

pub fn egl_err(api: &EglApi) -> EglInt {
    // SAFETY: `eglGetError` has no preconditions.
    unsafe { (api.egl_get_error)() }
}

pub fn has_egl_extension(api: &EglApi, display: EglDisplay, ext: &str) -> bool {
    // SAFETY: `display` is initialized.
    let ptr = unsafe { (api.egl_query_string)(display, EGL_EXTENSIONS) };
    if ptr.is_null() {
        return false;
    }
    // SAFETY: `eglQueryString` returns a static NUL-terminated string.
    let s = unsafe { std::ffi::CStr::from_ptr(ptr) }.to_string_lossy();
    s.split_whitespace().any(|tok| tok == ext)
}

pub fn choose_egl_config(api: &EglApi, display: EglDisplay) -> Result<EglConfig, String> {
    let attrs_es3 = [
        EGL_RED_SIZE,
        8,
        EGL_GREEN_SIZE,
        8,
        EGL_BLUE_SIZE,
        8,
        EGL_ALPHA_SIZE,
        8,
        EGL_SURFACE_TYPE,
        EGL_WINDOW_BIT | EGL_PBUFFER_BIT,
        EGL_RENDERABLE_TYPE,
        EGL_OPENGL_ES3_BIT,
        EGL_NONE,
    ];
    let mut cfg: EglConfig = std::ptr::null_mut();
    let mut count: EglInt = 0;
    // SAFETY: Querying 1 matching EGL config.
    if unsafe { (api.egl_choose_config)(display, attrs_es3.as_ptr(), &mut cfg, 1, &mut count) }
        != EGL_FALSE
        && count > 0
    {
        return Ok(cfg);
    }
    let attrs_es2 = [
        EGL_RED_SIZE,
        8,
        EGL_GREEN_SIZE,
        8,
        EGL_BLUE_SIZE,
        8,
        EGL_ALPHA_SIZE,
        8,
        EGL_SURFACE_TYPE,
        EGL_WINDOW_BIT | EGL_PBUFFER_BIT,
        EGL_RENDERABLE_TYPE,
        EGL_OPENGL_ES2_BIT,
        EGL_NONE,
    ];
    // SAFETY: Fallback to ES2-renderable config.
    if unsafe { (api.egl_choose_config)(display, attrs_es2.as_ptr(), &mut cfg, 1, &mut count) }
        != EGL_FALSE
        && count > 0
    {
        return Ok(cfg);
    }
    Err(format!("eglChooseConfig failed (err=0x{:x})", egl_err(api)))
}

pub fn create_egl_context(
    api: &EglApi,
    display: EglDisplay,
    config: EglConfig,
) -> Result<EglContext, String> {
    for ver in [3, 2] {
        let attrs = [EGL_CONTEXT_CLIENT_VERSION, ver, EGL_NONE];
        // SAFETY: Creating standalone GLES context on initialized `display`.
        let ctx =
            unsafe { (api.egl_create_context)(display, config, EGL_NO_CONTEXT, attrs.as_ptr()) };
        if ctx != EGL_NO_CONTEXT {
            return Ok(ctx);
        }
    }
    Err(format!(
        "eglCreateContext failed (err=0x{:x})",
        egl_err(api)
    ))
}

pub fn create_egl_image_for_ahb(
    api: &EglApi,
    display: EglDisplay,
    ahb: &OwnedAhb,
) -> Result<EglImageKhr, String> {
    // SAFETY: `ahb` is a live `AHardwareBuffer*`.
    let client_buf = unsafe { (api.egl_get_native_client_buffer)(ahb.as_ptr()) };
    if client_buf.is_null() {
        return Err("eglGetNativeClientBufferANDROID returned null".into());
    }
    let attrs = [EGL_IMAGE_PRESERVED_KHR, EGL_TRUE as EglInt, EGL_NONE];
    // SAFETY: Importing Android native client buffer into EGLImageKHR.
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
            "eglCreateImageKHR(EGL_NATIVE_BUFFER_ANDROID) failed (err=0x{:x})",
            egl_err(api)
        ));
    }
    Ok(img)
}

pub fn wait_acquire_fence_on_gpu(
    api: &EglApi,
    display: EglDisplay,
    has_native_fence: bool,
    fence: OwnedFd,
) {
    if !has_native_fence {
        return;
    }
    let (Some(create_sync), Some(wait_sync), Some(destroy_sync)) = (
        api.egl_create_sync_khr,
        api.egl_wait_sync_khr,
        api.egl_destroy_sync_khr,
    ) else {
        return;
    };
    let raw_fd = fence.into_raw_fd();
    let attrs = [EGL_SYNC_NATIVE_FENCE_FD_ANDROID, raw_fd, EGL_NONE];
    // SAFETY: `raw_fd` is a valid kernel `sync_file` FD; EGL takes ownership on success.
    let sync = unsafe { create_sync(display, EGL_SYNC_NATIVE_FENCE_ANDROID, attrs.as_ptr()) };
    if sync == EGL_NO_SYNC_KHR {
        // SAFETY: EGL did not adopt `raw_fd` on error; close it to avoid leaking.
        unsafe { libc::close(raw_fd) };
        return;
    }
    // SAFETY: Enqueueing GPU-side wait and immediately deleting client handle.
    unsafe {
        wait_sync(display, sync, 0);
        destroy_sync(display, sync);
    }
}

pub fn create_draw_done_fence(
    api: &EglApi,
    display: EglDisplay,
    has_native_fence: bool,
) -> Option<OwnedFd> {
    if !has_native_fence {
        // SAFETY: Context is current; ensuring commands are submitted.
        unsafe { (api.gl_flush)() };
        return None;
    }
    let create_sync = api.egl_create_sync_khr?;
    let dup_fd = api.egl_dup_native_fence_fd?;
    let destroy_sync = api.egl_destroy_sync_khr?;
    let attrs = [EGL_NONE];
    // SAFETY: Creating native fence sync on current GLES context.
    let sync = unsafe { create_sync(display, EGL_SYNC_NATIVE_FENCE_ANDROID, attrs.as_ptr()) };
    if sync == EGL_NO_SYNC_KHR {
        // SAFETY: Context is current.
        unsafe { (api.gl_flush)() };
        return None;
    }
    // SAFETY: Flushing before duping native fence fd as required by EGL_ANDROID_native_fence_sync.
    unsafe { (api.gl_flush)() };
    // SAFETY: `sync` is a valid native fence EGLSyncKHR.
    let raw_fd = unsafe { dup_fd(display, sync) };
    // SAFETY: Releasing EGLSync handle; duplicated fd remains independent.
    unsafe { destroy_sync(display, sync) };
    if raw_fd >= 0 {
        // SAFETY: `raw_fd` is a freshly duplicated kernel `sync_file` FD owned by us.
        Some(unsafe { OwnedFd::from_raw_fd(raw_fd) })
    } else {
        None
    }
}

fn compile_shader(api: &EglApi, kind: c_uint, src: &str) -> Result<c_uint, String> {
    let c_src = CString::new(src).map_err(|_| "shader source contains NUL")?;
    let ptr = c_src.as_ptr();
    // SAFETY: Context is current; compiling GLSL shader from NUL-terminated string.
    let shader = unsafe { (api.gl_create_shader)(kind) };
    if shader == 0 {
        return Err("glCreateShader returned 0".into());
    }
    // SAFETY: `ptr` points to a NUL-terminated shader string.
    unsafe {
        (api.gl_shader_source)(shader, 1, &ptr, std::ptr::null());
        (api.gl_compile_shader)(shader);
    }
    let mut ok: c_int = 0;
    // SAFETY: Querying compile status on valid shader object.
    unsafe { (api.gl_get_shaderiv)(shader, GL_COMPILE_STATUS, &mut ok) };
    if ok == 0 {
        let mut log = [0u8; 512];
        let mut len: c_int = 0;
        // SAFETY: Reading shader info log into stack buffer.
        unsafe {
            (api.gl_get_shader_info_log)(
                shader,
                log.len() as c_int,
                &mut len,
                log.as_mut_ptr().cast(),
            );
            (api.gl_delete_shader)(shader);
        }
        let msg = String::from_utf8_lossy(&log[..len.max(0) as usize]).into_owned();
        return Err(format!("shader compile failed: {msg}"));
    }
    Ok(shader)
}

pub fn compile_program(api: &EglApi) -> Result<ShaderProgram, String> {
    let vs = compile_shader(api, GL_VERTEX_SHADER, VERTEX_SHADER_SRC)?;
    let fs = match compile_shader(api, GL_FRAGMENT_SHADER, FRAGMENT_SHADER_SRC) {
        Ok(s) => s,
        Err(err) => {
            // SAFETY: Releasing vertex shader on fragment compile failure.
            unsafe { (api.gl_delete_shader)(vs) };
            return Err(err);
        }
    };
    // SAFETY: Context is current; linking shader program.
    let program = unsafe { (api.gl_create_program)() };
    if program == 0 {
        // SAFETY: Cleaning up compiled shaders.
        unsafe {
            (api.gl_delete_shader)(vs);
            (api.gl_delete_shader)(fs);
        }
        return Err("glCreateProgram returned 0".into());
    }
    // SAFETY: Attaching and linking valid shader objects.
    unsafe {
        (api.gl_attach_shader)(program, vs);
        (api.gl_attach_shader)(program, fs);
        (api.gl_link_program)(program);
        (api.gl_delete_shader)(vs);
        (api.gl_delete_shader)(fs);
    }
    let mut linked: c_int = 0;
    // SAFETY: Querying link status on valid program object.
    unsafe { (api.gl_get_programiv)(program, GL_LINK_STATUS, &mut linked) };
    if linked == 0 {
        let mut log = [0u8; 512];
        let mut len: c_int = 0;
        // SAFETY: Reading program info log and freeing program on error.
        unsafe {
            (api.gl_get_program_info_log)(
                program,
                log.len() as c_int,
                &mut len,
                log.as_mut_ptr().cast(),
            );
            (api.gl_delete_program)(program);
        }
        let msg = String::from_utf8_lossy(&log[..len.max(0) as usize]).into_owned();
        return Err(format!("program link failed: {msg}"));
    }

    // SAFETY: Querying attribute and uniform locations on linked program.
    unsafe {
        let a_pos = (api.gl_get_attrib_location)(program, c"aPos".as_ptr());
        let a_tex = (api.gl_get_attrib_location)(program, c"aTex".as_ptr());
        if a_pos < 0 || a_tex < 0 {
            (api.gl_delete_program)(program);
            return Err("missing required shader attributes aPos/aTex".into());
        }
        Ok(ShaderProgram {
            program,
            a_pos: a_pos as c_uint,
            a_tex: a_tex as c_uint,
            u_tex: (api.gl_get_uniform_location)(program, c"uTex".as_ptr()),
            u_mode: (api.gl_get_uniform_location)(program, c"uMode".as_ptr()),
            u_force_opaque: (api.gl_get_uniform_location)(program, c"uForceOpaque".as_ptr()),
            u_swizzle_rb: (api.gl_get_uniform_location)(program, c"uSwizzleRb".as_ptr()),
            u_alpha: (api.gl_get_uniform_location)(program, c"uAlpha".as_ptr()),
            u_color: (api.gl_get_uniform_location)(program, c"uColor".as_ptr()),
        })
    }
}
