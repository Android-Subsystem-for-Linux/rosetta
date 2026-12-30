//! Offscreen AHB ring target and single-pass GLSL ES 1.00 external-OES composition shader for
//! `NativeEglPresenter`, delegating EGL fence, AHB FBO binding, and shader compilation to
//! `asl_ndk_compat::egl` and `asl_media::egl_blitter`.

use std::ffi::{c_int, c_uint};
use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use asl_media::egl_blitter::{AhbFboAttachment, compile_program as compile_gl_program};
use asl_ndk_compat::ahb::OwnedAhb;
use asl_ndk_compat::egl::{
    EglApi, EglDisplay, EglNativeFence, glDeleteProgram, glGetAttribLocation, glGetUniformLocation,
    wait_native_fence_fd,
};
use log::warn;
use ndk_sys::{AHardwareBuffer_Format, AHardwareBuffer_UsageFlags};

use crate::util::MutexUnpoisonExt;

const OFFSCREEN_RING_LEN: usize = 3;
pub(super) const FENCE_CPU_WAIT_TIMEOUT: Duration = Duration::from_millis(500);

pub type ReleaseFenceSlot = Arc<Mutex<Option<OwnedFd>>>;

pub struct ComposedAhbFrame {
    pub ahb: OwnedAhb,
    pub acquire_fence: Option<OwnedFd>,
    pub target_release_slot: ReleaseFenceSlot,
}

struct OffscreenTarget {
    ahb: OwnedAhb,
    attachment: AhbFboAttachment,
    release_fence: ReleaseFenceSlot,
}

fn create_offscreen_target(
    api: &EglApi,
    display: EglDisplay,
    width: i32,
    height: i32,
) -> Result<OffscreenTarget, String> {
    let format = AHardwareBuffer_Format::AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM.0;
    let base_usage = AHardwareBuffer_UsageFlags::AHARDWAREBUFFER_USAGE_GPU_FRAMEBUFFER.0
        | AHardwareBuffer_UsageFlags::AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE.0;
    let overlay_usage =
        base_usage | AHardwareBuffer_UsageFlags::AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY.0;
    let ahb = OwnedAhb::allocate(width as u32, height as u32, format, overlay_usage)
        .or_else(|_| OwnedAhb::allocate(width as u32, height as u32, format, base_usage))
        .map_err(|err| format!("allocate offscreen compose AHB {width}x{height} failed: {err}"))?;
    // SAFETY: Caller has a current GLES context on `display`.
    let attachment = unsafe { AhbFboAttachment::create(display, api, &ahb)? };
    Ok(OffscreenTarget {
        ahb,
        attachment,
        release_fence: Arc::new(Mutex::new(None)),
    })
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
            // SAFETY: `display` owns `t.attachment`; `context_current` reflects current context state.
            unsafe { t.attachment.destroy(display, api, context_current) };
        }
        self.width = 0;
        self.height = 0;
        self.next_idx = 0;
    }

    pub fn acquire_next(
        &mut self,
        api: &EglApi,
        display: EglDisplay,
        native_fence: Option<EglNativeFence>,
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
                            // SAFETY: Context is current on `display`.
                            unsafe { t.attachment.destroy(display, api, true) };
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
        let prev_fence = target.release_fence.lock_unpoison().take();
        if let Some(fence) = prev_fence {
            // SAFETY: Context is current on `display`.
            if let Err(err) = unsafe {
                wait_native_fence_fd(display, native_fence, fence, FENCE_CPU_WAIT_TIMEOUT)
            } {
                warn!("offscreen target release fence wait failed: {err}");
            }
        }
        Ok((
            target.attachment.fbo,
            target.ahb.clone(),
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
uniform int uForceOpaque;
uniform int uSwizzleRb;
uniform float uAlpha;
void main() {
    vec4 c = texture2D(uTex, vTex);
    if (uSwizzleRb != 0) {
        c = vec4(c.b, c.g, c.r, c.a);
    }
    if (uForceOpaque != 0) {
        c.a = 1.0;
    }
    gl_FragColor = c * uAlpha;
}
";

pub struct ShaderProgram {
    pub program: c_uint,
    pub a_pos: c_uint,
    pub a_tex: c_uint,
    pub u_tex: c_int,
    pub u_force_opaque: c_int,
    pub u_swizzle_rb: c_int,
    pub u_alpha: c_int,
}

pub fn compile_program() -> Result<ShaderProgram, String> {
    let program = compile_gl_program(VERTEX_SHADER_SRC, FRAGMENT_SHADER_SRC, "native_egl")?;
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
            u_force_opaque: glGetUniformLocation(program, c"uForceOpaque".as_ptr()),
            u_swizzle_rb: glGetUniformLocation(program, c"uSwizzleRb".as_ptr()),
            u_alpha: glGetUniformLocation(program, c"uAlpha".as_ptr()),
        })
    }
}
