//! EGL config/context bootstrap, `EGLImageKHR` import helper, and single-pass GLSL ES 1.00
//! external-OES composition shader for `NativeEglPresenter`.

use std::collections::HashMap;
use std::ffi::{CString, c_int, c_uint};
use std::os::fd::{AsFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd};
use std::sync::{Arc, Mutex};

use ndk::hardware_buffer::{HardwareBufferDesc, HardwareBufferUsage};
use ndk::hardware_buffer_format::HardwareBufferFormat;

use super::ahb_2d::OwnedAhb;
use asl_ndk_compat::egl::*;

const OFFSCREEN_RING_LEN: usize = 3;

pub type ReleaseFenceSlot = Arc<Mutex<Option<OwnedFd>>>;

pub struct ComposedAhbFrame {
    pub ahb: OwnedAhb,
    pub acquire_fence: Option<OwnedFd>,
    pub release_fences: HashMap<u32, OwnedFd>,
    pub target_release_slot: ReleaseFenceSlot,
}

pub struct OffscreenTarget {
    pub ahb: OwnedAhb,
    pub egl_image: EglImageKhr,
    pub gl_tex: c_uint,
    pub fbo: c_uint,
    pub release_fence: ReleaseFenceSlot,
}

fn destroy_offscreen_target(
    api: &EglApi,
    display: EglDisplay,
    target: &OffscreenTarget,
    context_current: bool,
) {
    // SAFETY: `eglDestroyImageKHR` is display-scoped; GL deletions run only when context is current.
    unsafe {
        if context_current {
            glDeleteFramebuffers(1, &target.fbo);
            glDeleteTextures(1, &target.gl_tex);
        }
        (api.egl_destroy_image_khr)(display, target.egl_image);
    }
}

fn create_offscreen_target(
    api: &EglApi,
    display: EglDisplay,
    width: i32,
    height: i32,
) -> Result<OffscreenTarget, String> {
    let mut desc = HardwareBufferDesc {
        width: width as u32,
        height: height as u32,
        layers: 1,
        format: HardwareBufferFormat::R8G8B8A8_UNORM,
        usage: HardwareBufferUsage::GPU_FRAMEBUFFER
            | HardwareBufferUsage::GPU_SAMPLED_IMAGE
            | HardwareBufferUsage::COMPOSER_OVERLAY,
        stride: 0,
    };
    let ahb = OwnedAhb::allocate(desc)
        .or_else(|| {
            desc.usage.remove(HardwareBufferUsage::COMPOSER_OVERLAY);
            OwnedAhb::allocate(desc)
        })
        .ok_or_else(|| format!("allocate offscreen compose AHB {width}x{height} failed"))?;
    let egl_image = create_egl_image_for_ahb(api, display, &ahb)?;
    let mut gl_tex: c_uint = 0;
    let mut fbo: c_uint = 0;
    // SAFETY: Context is current; binding target AHB EGLImage to GL_TEXTURE_2D + FBO.
    unsafe {
        glGenTextures(1, &mut gl_tex);
        if gl_tex == 0 {
            (api.egl_destroy_image_khr)(display, egl_image);
            return Err(format!("glGenTextures failed for {width}x{height}"));
        }
        glBindTexture(GL_TEXTURE_2D, gl_tex);
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
        (api.gl_egl_image_target_texture_2d_oes)(GL_TEXTURE_2D, egl_image);
        glGenFramebuffers(1, &mut fbo);
        if fbo == 0 {
            glBindTexture(GL_TEXTURE_2D, 0);
            glDeleteTextures(1, &gl_tex);
            (api.egl_destroy_image_khr)(display, egl_image);
            return Err(format!("glGenFramebuffers failed for {width}x{height}"));
        }
        glBindFramebuffer(GL_FRAMEBUFFER, fbo);
        glFramebufferTexture2D(
            GL_FRAMEBUFFER,
            GL_COLOR_ATTACHMENT0,
            GL_TEXTURE_2D,
            gl_tex,
            0,
        );
        let status = glCheckFramebufferStatus(GL_FRAMEBUFFER);
        glBindFramebuffer(GL_FRAMEBUFFER, 0);
        glBindTexture(GL_TEXTURE_2D, 0);
        if status != GL_FRAMEBUFFER_COMPLETE {
            glDeleteFramebuffers(1, &fbo);
            glDeleteTextures(1, &gl_tex);
            (api.egl_destroy_image_khr)(display, egl_image);
            return Err(format!(
                "offscreen AHB FBO incomplete (status=0x{status:x}) for {width}x{height}"
            ));
        }
    }
    Ok(OffscreenTarget {
        ahb,
        egl_image,
        gl_tex,
        fbo,
        release_fence: Arc::new(Mutex::new(None)),
    })
}

fn poll_sync_fd_cpu(fd: BorrowedFd<'_>) {
    let mut pfds = [rustix::event::PollFd::new(
        &fd,
        rustix::event::PollFlags::IN,
    )];
    let timeout = rustix::event::Timespec {
        tv_sec: 0,
        tv_nsec: 500_000_000,
    };
    let _ = rustix::event::poll(&mut pfds, Some(&timeout));
}

fn wait_release_fence(api: &EglApi, display: EglDisplay, has_native_fence: bool, fence: OwnedFd) {
    wait_acquire_fence_on_gpu(api, display, has_native_fence, fence);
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
        for t in self.targets.drain(..) {
            destroy_offscreen_target(api, display, &t, context_current);
        }
        self.width = 0;
        self.height = 0;
        self.next_idx = 0;
    }

    pub fn acquire_next(
        &mut self,
        api: &EglApi,
        display: EglDisplay,
        has_native_fence: bool,
        width: i32,
        height: i32,
    ) -> Result<(c_uint, OwnedAhb, ReleaseFenceSlot), String> {
        if self.width != width || self.height != height || self.targets.len() != OFFSCREEN_RING_LEN
        {
            self.clear(api, display, true);
            let mut targets = Vec::with_capacity(OFFSCREEN_RING_LEN);
            for _ in 0..OFFSCREEN_RING_LEN {
                match create_offscreen_target(api, display, width, height) {
                    Ok(target) => targets.push(target),
                    Err(err) => {
                        for t in &targets {
                            destroy_offscreen_target(api, display, t, true);
                        }
                        return Err(err);
                    }
                }
            }
            self.targets = targets;
            self.width = width;
            self.height = height;
            self.next_idx = 0;
        }
        let idx = self.next_idx;
        self.next_idx = (self.next_idx + 1) % self.targets.len();
        let target = &self.targets[idx];
        let prev_fence = target
            .release_fence
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(fence) = prev_fence {
            wait_release_fence(api, display, has_native_fence, fence);
        }
        Ok((
            target.fbo,
            target.ahb.clone_ref(),
            Arc::clone(&target.release_fence),
        ))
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

pub fn egl_err() -> EglInt {
    // SAFETY: `eglGetError` has no preconditions.
    unsafe { eglGetError() }
}

pub fn has_egl_extension(display: EglDisplay, ext: &str) -> bool {
    // SAFETY: `display` is initialized.
    let ptr = unsafe { eglQueryString(display, EGL_EXTENSIONS) };
    if ptr.is_null() {
        return false;
    }
    // SAFETY: `eglQueryString` returns a static NUL-terminated string.
    let s = unsafe { std::ffi::CStr::from_ptr(ptr) }.to_string_lossy();
    s.split_whitespace().any(|tok| tok == ext)
}

pub fn choose_egl_config(display: EglDisplay) -> Result<EglConfig, String> {
    let attrs = [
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
    if unsafe { eglChooseConfig(display, attrs.as_ptr(), &mut cfg, 1, &mut count) } != EGL_FALSE
        && count > 0
    {
        return Ok(cfg);
    }
    Err(format!("eglChooseConfig failed (err=0x{:x})", egl_err()))
}

pub fn create_egl_context(display: EglDisplay, config: EglConfig) -> Result<EglContext, String> {
    let attrs = [EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE];
    // SAFETY: Creating standalone GLES 3 context on initialized `display`.
    let ctx = unsafe { eglCreateContext(display, config, EGL_NO_CONTEXT, attrs.as_ptr()) };
    if ctx != EGL_NO_CONTEXT {
        Ok(ctx)
    } else {
        Err(format!(
            "eglCreateContext(ES3) failed (err=0x{:x})",
            egl_err()
        ))
    }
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
            egl_err()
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
        poll_sync_fd_cpu(fence.as_fd());
        return;
    }
    let (Some(create_sync), Some(wait_sync), Some(destroy_sync)) = (
        api.egl_create_sync_khr,
        api.egl_wait_sync_khr,
        api.egl_destroy_sync_khr,
    ) else {
        poll_sync_fd_cpu(fence.as_fd());
        return;
    };
    let raw_fd = fence.into_raw_fd();
    let attrs = [EGL_SYNC_NATIVE_FENCE_FD_ANDROID, raw_fd, EGL_NONE];
    // SAFETY: `raw_fd` is a valid kernel `sync_file` FD; EGL takes ownership on success.
    let sync = unsafe { create_sync(display, EGL_SYNC_NATIVE_FENCE_ANDROID, attrs.as_ptr()) };
    if sync == EGL_NO_SYNC_KHR {
        // SAFETY: EGL did not adopt `raw_fd` on error; fall back to CPU wait and close it.
        let owned = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        poll_sync_fd_cpu(owned.as_fd());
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
        unsafe { glFlush() };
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
        unsafe { glFlush() };
        return None;
    }
    // SAFETY: Flushing before duping native fence fd as required by EGL_ANDROID_native_fence_sync.
    unsafe { glFlush() };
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

fn compile_shader(kind: c_uint, src: &str) -> Result<c_uint, String> {
    let c_src = CString::new(src).map_err(|_| "shader source contains NUL")?;
    let ptr = c_src.as_ptr();
    // SAFETY: Context is current; compiling GLSL shader from NUL-terminated string.
    let shader = unsafe { glCreateShader(kind) };
    if shader == 0 {
        return Err("glCreateShader returned 0".into());
    }
    // SAFETY: `ptr` points to a NUL-terminated shader string.
    unsafe {
        glShaderSource(shader, 1, &ptr, std::ptr::null());
        glCompileShader(shader);
    }
    let mut ok: c_int = 0;
    // SAFETY: Querying compile status on valid shader object.
    unsafe { glGetShaderiv(shader, GL_COMPILE_STATUS, &mut ok) };
    if ok == 0 {
        let mut log = [0u8; 512];
        let mut len: c_int = 0;
        // SAFETY: Reading shader info log into stack buffer.
        unsafe {
            glGetShaderInfoLog(
                shader,
                log.len() as c_int,
                &mut len,
                log.as_mut_ptr().cast(),
            );
            glDeleteShader(shader);
        }
        let used = (len.max(0) as usize).min(log.len());
        let msg = String::from_utf8_lossy(&log[..used]).into_owned();
        return Err(format!("shader compile failed: {msg}"));
    }
    Ok(shader)
}

pub fn compile_program() -> Result<ShaderProgram, String> {
    let vs = compile_shader(GL_VERTEX_SHADER, VERTEX_SHADER_SRC)?;
    let fs = match compile_shader(GL_FRAGMENT_SHADER, FRAGMENT_SHADER_SRC) {
        Ok(s) => s,
        Err(err) => {
            // SAFETY: Releasing vertex shader on fragment compile failure.
            unsafe { glDeleteShader(vs) };
            return Err(err);
        }
    };
    // SAFETY: Context is current; linking shader program.
    let program = unsafe { glCreateProgram() };
    if program == 0 {
        // SAFETY: Cleaning up compiled shaders.
        unsafe {
            glDeleteShader(vs);
            glDeleteShader(fs);
        }
        return Err("glCreateProgram returned 0".into());
    }
    // SAFETY: Attaching and linking valid shader objects.
    unsafe {
        glAttachShader(program, vs);
        glAttachShader(program, fs);
        glLinkProgram(program);
        glDeleteShader(vs);
        glDeleteShader(fs);
    }
    let mut linked: c_int = 0;
    // SAFETY: Querying link status on valid program object.
    unsafe { glGetProgramiv(program, GL_LINK_STATUS, &mut linked) };
    if linked == 0 {
        let mut log = [0u8; 512];
        let mut len: c_int = 0;
        // SAFETY: Reading program info log and freeing program on error.
        unsafe {
            glGetProgramInfoLog(
                program,
                log.len() as c_int,
                &mut len,
                log.as_mut_ptr().cast(),
            );
            glDeleteProgram(program);
        }
        let used = (len.max(0) as usize).min(log.len());
        let msg = String::from_utf8_lossy(&log[..used]).into_owned();
        return Err(format!("program link failed: {msg}"));
    }

    // SAFETY: Querying attribute and uniform locations on linked program.
    unsafe {
        let a_pos = glGetAttribLocation(program, c"aPos".as_ptr());
        let a_tex = glGetAttribLocation(program, c"aTex".as_ptr());
        if a_pos < 0 || a_tex < 0 {
            glDeleteProgram(program);
            return Err("missing required shader attributes aPos/aTex".into());
        }
        Ok(ShaderProgram {
            program,
            a_pos: a_pos as c_uint,
            a_tex: a_tex as c_uint,
            u_tex: glGetUniformLocation(program, c"uTex".as_ptr()),
            u_mode: glGetUniformLocation(program, c"uMode".as_ptr()),
            u_force_opaque: glGetUniformLocation(program, c"uForceOpaque".as_ptr()),
            u_swizzle_rb: glGetUniformLocation(program, c"uSwizzleRb".as_ptr()),
            u_alpha: glGetUniformLocation(program, c"uAlpha".as_ptr()),
            u_color: glGetUniformLocation(program, c"uColor".as_ptr()),
        })
    }
}
