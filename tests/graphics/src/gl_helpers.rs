//! Shared EGL/GLES/Desktop-GL helpers for `gfxbench` probes.

#[cfg(target_os = "linux")]
use crate::gl_sys::gl;
use crate::gl_sys::{LoadedEgl, LoadedGles, egl, gles};
use egl::types::{
    EGLConfig, EGLContext, EGLDisplay, EGLImageKHR, EGLSurface, EGLSyncKHR, EGLenum, EGLint,
};
use gles::types::{GLenum, GLuint};
use std::ffi::CString;
#[cfg(target_os = "linux")]
use std::ffi::c_void;
use std::ptr;

pub const QUAD_VS: &str = concat!(
    "attribute vec2 a_pos;\n",
    "attribute vec2 a_uv;\n",
    "varying vec2 v_uv;\n",
    "void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }\n",
);

pub const QUAD_FS: &str = concat!(
    "precision mediump float;\n",
    "varying vec2 v_uv;\n",
    "uniform sampler2D u_tex;\n",
    "void main() { gl_FragColor = texture2D(u_tex, v_uv); }\n",
);

#[derive(Clone, Copy)]
pub enum EglTarget {
    DefaultGles,
    #[cfg(target_os = "linux")]
    DefaultDesktopGl,
    #[cfg(target_os = "linux")]
    Gbm(*mut c_void),
}

pub struct EglEnv {
    pub dpy: EGLDisplay,
    pub cfg: EGLConfig,
    pub es3: bool,
}

fn egl_err(e: &egl::Egl, op: &str) -> String {
    // SAFETY: queries last EGL error on this thread.
    let err = unsafe { e.GetError() };
    format!("{op} failed: 0x{err:x}")
}

impl EglEnv {
    pub fn init(loaded: &LoadedEgl, target: EglTarget) -> Result<Self, String> {
        let e = &loaded.api;
        let (dpy, api, surface_type, bits, alpha) = match target {
            EglTarget::DefaultGles => (
                // SAFETY: `EGL_DEFAULT_DISPLAY` is null.
                unsafe { e.GetDisplay(ptr::null_mut()) },
                egl::OPENGL_ES_API,
                egl::PBUFFER_BIT,
                &[egl::OPENGL_ES3_BIT, egl::OPENGL_ES2_BIT][..],
                Some(8),
            ),
            #[cfg(target_os = "linux")]
            EglTarget::DefaultDesktopGl => (
                // SAFETY: `EGL_DEFAULT_DISPLAY` is null.
                unsafe { e.GetDisplay(ptr::null_mut()) },
                egl::OPENGL_API,
                egl::PBUFFER_BIT,
                &[egl::OPENGL_BIT][..],
                Some(8),
            ),
            #[cfg(target_os = "linux")]
            EglTarget::Gbm(gbm_dev) => {
                let dpy = if e.GetPlatformDisplayEXT.is_loaded() {
                    // SAFETY: acquires EGLDisplay for `EGL_PLATFORM_GBM_KHR`.
                    unsafe { e.GetPlatformDisplayEXT(egl::PLATFORM_GBM_KHR, gbm_dev, ptr::null()) }
                } else {
                    // SAFETY: fallback to legacy `eglGetDisplay(gbm_dev)`.
                    unsafe { e.GetDisplay(gbm_dev) }
                };
                (
                    dpy,
                    egl::OPENGL_ES_API,
                    egl::WINDOW_BIT,
                    &[egl::OPENGL_ES3_BIT, egl::OPENGL_ES2_BIT][..],
                    None,
                )
            }
        };
        if dpy.is_null() {
            return Err("eglGetDisplay returned NO_DISPLAY".to_string());
        }
        let (mut major, mut minor) = (0, 0);
        // SAFETY: `dpy` is a live EGL display handle.
        if unsafe { e.Initialize(dpy, &raw mut major, &raw mut minor) } == egl::FALSE {
            return Err(egl_err(e, "eglInitialize"));
        }
        // SAFETY: binds requested EGL client API on this thread.
        if unsafe { e.BindAPI(api) } == egl::FALSE && api == egl::OPENGL_API {
            return Err("eglBindAPI(EGL_OPENGL_API) failed".to_string());
        }
        let Some((cfg, bit)) = choose_egl_config(e, dpy, surface_type, bits, alpha) else {
            if api == egl::OPENGL_API {
                // SAFETY: restores OpenGL ES client API before returning on config failure.
                unsafe {
                    let _ = e.BindAPI(egl::OPENGL_ES_API);
                }
            }
            return Err(format!(
                "eglChooseConfig(surface=0x{surface_type:x}) found no config"
            ));
        };
        Ok(Self {
            dpy,
            cfg,
            es3: bit == egl::OPENGL_ES3_BIT,
        })
    }

    pub fn create_pbuffer(&self, loaded: &LoadedEgl, w: i32, h: i32) -> Result<EGLSurface, String> {
        let attribs = [
            egl::WIDTH as EGLint,
            w,
            egl::HEIGHT as EGLint,
            h,
            egl::NONE as EGLint,
        ];
        // SAFETY: `self.dpy` and `self.cfg` are initialized EGL handles.
        let surf = unsafe {
            loaded
                .api
                .CreatePbufferSurface(self.dpy, self.cfg, attribs.as_ptr())
        };
        if surf.is_null() {
            return Err(egl_err(
                &loaded.api,
                &format!("eglCreatePbufferSurface({w}x{h})"),
            ));
        }
        Ok(surf)
    }

    pub fn create_context(
        &self,
        loaded: &LoadedEgl,
        share: EGLContext,
    ) -> Result<EGLContext, String> {
        let version = if self.es3 { 3 } else { 2 };
        let attribs = [
            egl::CONTEXT_CLIENT_VERSION as EGLint,
            version,
            egl::NONE as EGLint,
        ];
        // SAFETY: `self.dpy` and `self.cfg` are live; `share` is NO_CONTEXT or a live context.
        let ctx = unsafe {
            loaded
                .api
                .CreateContext(self.dpy, self.cfg, share, attribs.as_ptr())
        };
        if ctx.is_null() {
            return Err(egl_err(
                &loaded.api,
                &format!("eglCreateContext(ES{version})"),
            ));
        }
        Ok(ctx)
    }

    pub fn make_current(
        &self,
        loaded: &LoadedEgl,
        surf: EGLSurface,
        ctx: EGLContext,
        label: &str,
    ) -> Result<(), String> {
        // SAFETY: `self.dpy`, `surf`, and `ctx` are live EGL handles.
        if unsafe { loaded.api.MakeCurrent(self.dpy, surf, surf, ctx) } == egl::FALSE {
            return Err(egl_err(&loaded.api, label));
        }
        Ok(())
    }

    pub fn unbind(&self, loaded: &LoadedEgl) {
        // SAFETY: unbinds the current EGL context on this thread.
        unsafe {
            let _ = loaded
                .api
                .MakeCurrent(self.dpy, ptr::null(), ptr::null(), ptr::null());
        }
    }

    pub fn destroy_pair(&self, loaded: &LoadedEgl, surf: EGLSurface, ctx: EGLContext) {
        // SAFETY: destroys EGL context and surface belonging to `self.dpy`.
        unsafe {
            let _ = loaded.api.DestroyContext(self.dpy, ctx);
            let _ = loaded.api.DestroySurface(self.dpy, surf);
        }
    }

    pub fn create_pbuffer_context(
        &self,
        loaded: &LoadedEgl,
        w: i32,
        h: i32,
    ) -> Result<(EGLSurface, EGLContext), String> {
        let surf = self.create_pbuffer(loaded, w, h)?;
        let ctx = self
            .create_context(loaded, egl::NO_CONTEXT)
            .inspect_err(|_| {
                // SAFETY: destroys pbuffer on context creation failure.
                unsafe {
                    let _ = loaded.api.DestroySurface(self.dpy, surf);
                }
            })?;
        Ok((surf, ctx))
    }

    pub fn create_bound_pbuffer_context(
        &self,
        loaded: &LoadedEgl,
        w: i32,
        h: i32,
    ) -> Result<(EGLSurface, EGLContext), String> {
        let (surf, ctx) = self.create_pbuffer_context(loaded, w, h)?;
        self.make_current(loaded, surf, ctx, "eglMakeCurrent")
            .inspect_err(|_| self.destroy_pair(loaded, surf, ctx))?;
        Ok((surf, ctx))
    }
}

fn choose_egl_config(
    e: &egl::Egl,
    dpy: EGLDisplay,
    surface_type: EGLenum,
    renderable_bits: &[EGLenum],
    alpha_bits: Option<EGLint>,
) -> Option<(EGLConfig, EGLenum)> {
    for &bit in renderable_bits {
        let mut attribs = [
            egl::SURFACE_TYPE as EGLint,
            surface_type as EGLint,
            egl::RENDERABLE_TYPE as EGLint,
            bit as EGLint,
            egl::RED_SIZE as EGLint,
            8,
            egl::GREEN_SIZE as EGLint,
            8,
            egl::BLUE_SIZE as EGLint,
            8,
            egl::NONE as EGLint,
            0,
            egl::NONE as EGLint,
        ];
        if let Some(a) = alpha_bits {
            attribs[10] = egl::ALPHA_SIZE as EGLint;
            attribs[11] = a;
        }
        let (mut cfg, mut num): (EGLConfig, EGLint) = (ptr::null(), 0);
        // SAFETY: `dpy` is initialized and `attribs` is `EGL_NONE`-terminated.
        let ok = unsafe { e.ChooseConfig(dpy, attribs.as_ptr(), &raw mut cfg, 1, &raw mut num) };
        if ok != egl::FALSE && num > 0 && !cfg.is_null() {
            return Some((cfg, bit));
        }
    }
    None
}

macro_rules! compile_program_with {
    ($api:expr, $gl:ident, $vs_src:expr, $fs_src:expr, $label:expr) => {{
        let compile = |kind: $gl::types::GLenum, src: &str| -> Result<$gl::types::GLuint, String> {
            let c_src = CString::new(src).map_err(|e| e.to_string())?;
            let ptr_src = c_src.as_ptr();
            // SAFETY: caller holds a current GL context and `ptr_src` is NUL-terminated.
            let shader = unsafe {
                let s = $api.CreateShader(kind);
                $api.ShaderSource(s, 1, &raw const ptr_src, ptr::null());
                $api.CompileShader(s);
                s
            };
            let mut status: $gl::types::GLint = 0;
            // SAFETY: queries compile status of `shader`.
            unsafe { $api.GetShaderiv(shader, $gl::COMPILE_STATUS, &raw mut status) };
            if status == 0 {
                // SAFETY: deletes failed shader handle.
                unsafe { $api.DeleteShader(shader) };
                return Err(format!("{} shader 0x{kind:x} compile failed", $label));
            }
            Ok(shader)
        };
        let vs = compile($gl::VERTEX_SHADER, $vs_src)?;
        let fs = compile($gl::FRAGMENT_SHADER, $fs_src).inspect_err(|_| {
            // SAFETY: deletes vertex shader on fragment compilation failure.
            unsafe { $api.DeleteShader(vs) };
        })?;
        // SAFETY: links program and releases intermediate shaders.
        let prog = unsafe {
            let p = $api.CreateProgram();
            $api.AttachShader(p, vs);
            $api.AttachShader(p, fs);
            $api.LinkProgram(p);
            $api.DeleteShader(vs);
            $api.DeleteShader(fs);
            p
        };
        let mut status: $gl::types::GLint = 0;
        // SAFETY: queries link status of `prog`.
        unsafe { $api.GetProgramiv(prog, $gl::LINK_STATUS, &raw mut status) };
        if status == 0 {
            // SAFETY: deletes failed program handle.
            unsafe { $api.DeleteProgram(prog) };
            Err(format!("{} glLinkProgram failed", $label))
        } else {
            Ok(prog)
        }
    }};
}

pub fn compile_quad_program(loaded: &LoadedGles) -> Result<GLuint, String> {
    compile_program_with!(&loaded.api, gles, QUAD_VS, QUAD_FS, "GLES")
}

#[cfg(target_os = "linux")]
pub fn compile_desktop_program(
    dgl: &gl::Gl,
    vs_src: &str,
    fs_src: &str,
) -> Result<gl::types::GLuint, String> {
    compile_program_with!(dgl, gl, vs_src, fs_src, "desktop GL")
}

pub fn set_tex2d_params(g: &gles::Gles2, tex: GLuint, min_filter: GLenum, mag_filter: GLenum) {
    // SAFETY: caller holds a current GLES context with live texture `tex`.
    unsafe {
        g.BindTexture(gles::TEXTURE_2D, tex);
        for (param, val) in [
            (gles::TEXTURE_MIN_FILTER, min_filter),
            (gles::TEXTURE_MAG_FILTER, mag_filter),
            (gles::TEXTURE_WRAP_S, gles::CLAMP_TO_EDGE),
            (gles::TEXTURE_WRAP_T, gles::CLAMP_TO_EDGE),
        ] {
            g.TexParameteri(gles::TEXTURE_2D, param, val as i32);
        }
    }
}

pub fn create_rgba_fbo(loaded: &LoadedGles, w: i32, h: i32) -> Result<(GLuint, GLuint), String> {
    let g = &loaded.api;
    let (mut tex, mut fbo) = (0u32, 0u32);
    // SAFETY: current GLES context is bound.
    unsafe { g.GenTextures(1, &raw mut tex) };
    set_tex2d_params(g, tex, gles::LINEAR, gles::LINEAR);
    // SAFETY: allocates RGBA8 backing storage and binds it to `fbo`.
    unsafe {
        g.TexImage2D(
            gles::TEXTURE_2D,
            0,
            gles::RGBA8 as i32,
            w,
            h,
            0,
            gles::RGBA,
            gles::UNSIGNED_BYTE,
            ptr::null(),
        );
        g.GenFramebuffers(1, &raw mut fbo);
        g.BindFramebuffer(gles::FRAMEBUFFER, fbo);
        g.FramebufferTexture2D(
            gles::FRAMEBUFFER,
            gles::COLOR_ATTACHMENT0,
            gles::TEXTURE_2D,
            tex,
            0,
        );
        let status = g.CheckFramebufferStatus(gles::FRAMEBUFFER);
        if status != gles::FRAMEBUFFER_COMPLETE {
            g.DeleteFramebuffers(1, &raw const fbo);
            g.DeleteTextures(1, &raw const tex);
            return Err(format!("FBO incomplete: 0x{status:x}"));
        }
    }
    Ok((fbo, tex))
}

pub fn draw_fullscreen_quad(
    g: &gles::Gles2,
    fbo: GLuint,
    prog: GLuint,
    tex: GLuint,
    w: i32,
    h: i32,
) {
    const QUAD: [f32; 16] = [
        -1.0, -1.0, 0.0, 0.0, 1.0, -1.0, 1.0, 0.0, -1.0, 1.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0,
    ];
    // SAFETY: caller holds a current GLES context with live `fbo`, `prog`, and `tex`.
    unsafe {
        g.BindFramebuffer(gles::FRAMEBUFFER, fbo);
        g.Viewport(0, 0, w, h);
        g.UseProgram(prog);
        g.ActiveTexture(gles::TEXTURE0);
        g.BindTexture(gles::TEXTURE_2D, tex);
        let u_tex = g.GetUniformLocation(prog, c"u_tex".as_ptr());
        if u_tex >= 0 {
            g.Uniform1i(u_tex, 0);
        }
        g.BindBuffer(gles::ARRAY_BUFFER, 0);
        let locs = [
            (g.GetAttribLocation(prog, c"a_pos".as_ptr()), 0usize),
            (g.GetAttribLocation(prog, c"a_uv".as_ptr()), 2usize),
        ];
        for (loc, off) in locs {
            if loc >= 0 {
                let idx = loc as u32;
                g.EnableVertexAttribArray(idx);
                g.VertexAttribPointer(
                    idx,
                    2,
                    gles::FLOAT,
                    gles::FALSE,
                    16,
                    QUAD.as_ptr().add(off).cast(),
                );
            }
        }
        g.DrawArrays(gles::TRIANGLE_STRIP, 0, 4);
        for (loc, _) in locs {
            if loc >= 0 {
                g.DisableVertexAttribArray(loc as u32);
            }
        }
    }
}

pub fn read_rgba(g: &gles::Gles2, x: i32, y: i32, w: i32, h: i32, out: &mut [u8]) {
    assert!(out.len() >= (w as usize) * (h as usize) * 4);
    // SAFETY: caller holds a current GLES context and `out` fits `w * h` RGBA8 pixels.
    unsafe {
        g.ReadPixels(
            x,
            y,
            w,
            h,
            gles::RGBA,
            gles::UNSIGNED_BYTE,
            out.as_mut_ptr().cast(),
        );
    }
}

pub fn sample_tex_to_fbo(
    g: &gles::Gles2,
    fbo: GLuint,
    prog: GLuint,
    tex: GLuint,
    (w, h): (i32, i32),
    out: &mut [u8],
) {
    draw_fullscreen_quad(g, fbo, prog, tex, w, h);
    read_rgba(g, 0, 0, w, h, out);
}

pub fn sample_image_to_fbo(
    g: &gles::Gles2,
    fbo: GLuint,
    prog: GLuint,
    tex: GLuint,
    img: EGLImageKHR,
    (w, h): (i32, i32),
    out: &mut [u8],
) {
    // SAFETY: binds `img` to `tex` on texture unit 0 in the current consumer context.
    unsafe { g.ActiveTexture(gles::TEXTURE0) };
    set_tex2d_params(g, tex, gles::NEAREST, gles::NEAREST);
    // SAFETY: `img` is a live EGLImageKHR and `tex` is bound to `GL_TEXTURE_2D`.
    unsafe { g.EGLImageTargetTexture2DOES(gles::TEXTURE_2D, img) };
    draw_fullscreen_quad(g, fbo, prog, tex, w, h);
    // SAFETY: ensures cross-group draw completes before readback.
    unsafe { g.Finish() };
    read_rgba(g, 0, 0, w, h, out);
}

pub fn create_fence_and_flush(
    loaded_egl: &LoadedEgl,
    loaded_gles: &LoadedGles,
    dpy: EGLDisplay,
) -> EGLSyncKHR {
    let e = &loaded_egl.api;
    let g = &loaded_gles.api;
    let sync = if e.CreateSyncKHR.is_loaded() {
        // SAFETY: `dpy` is initialized and producer context is current.
        unsafe { e.CreateSyncKHR(dpy, egl::SYNC_FENCE_KHR, ptr::null()) }
    } else {
        ptr::null()
    };
    // SAFETY: flushes GPU queue so fence becomes visible to other share groups.
    unsafe {
        if sync.is_null() {
            g.Finish();
        } else {
            g.Flush();
        }
    }
    sync
}

pub fn wait_and_destroy_fence(
    loaded_egl: &LoadedEgl,
    dpy: EGLDisplay,
    sync: EGLSyncKHR,
) -> Result<(), String> {
    if sync.is_null() {
        return Ok(());
    }
    let e = &loaded_egl.api;
    // SAFETY: GPU-side cross-share-group wait in consumer context when supported.
    let waited =
        e.WaitSyncKHR.is_loaded() && unsafe { e.WaitSyncKHR(dpy, sync, 0) } == egl::TRUE as i32;
    let mut res = Ok(());
    if !waited && e.ClientWaitSyncKHR.is_loaded() {
        // SAFETY: bounded fallback client wait if `eglWaitSyncKHR` is unavailable.
        let rc = unsafe {
            e.ClientWaitSyncKHR(dpy, sync, egl::SYNC_FLUSH_COMMANDS_BIT as i32, egl::FOREVER)
        };
        if rc != egl::CONDITION_SATISFIED as i32 {
            res = Err(format!("eglClientWaitSyncKHR failed: 0x{rc:x}"));
        }
    }
    if e.DestroySyncKHR.is_loaded() {
        // SAFETY: releases sync object created by `eglCreateSyncKHR`.
        unsafe {
            let _ = e.DestroySyncKHR(dpy, sync);
        }
    }
    res
}

pub fn assert_pixel_near(got: &[u8], want: &[u8], tol: u8, label: &str) -> Result<(), String> {
    if got.len() < want.len()
        || got
            .iter()
            .zip(want.iter())
            .any(|(&g, &w)| g.abs_diff(w) > tol)
    {
        return Err(format!("{label}: got={got:?} want={want:?}"));
    }
    Ok(())
}

pub fn rgba_at(buf: &[u8], width: usize, x: usize, y: usize) -> [u8; 4] {
    let off = (y * width + x) * 4;
    [buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]
}

#[cfg(any(target_os = "linux", test))]
pub fn rgb_at(buf: &[u8], width: usize, x: usize, y: usize) -> [u8; 3] {
    let off = (y * width + x) * 3;
    [buf[off], buf[off + 1], buf[off + 2]]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assert_pixel_near_checks_tolerance_and_channels() {
        assert!(assert_pixel_near(&[100, 150, 200, 255], &[102, 148, 200], 2, "rgb").is_ok());
        assert!(assert_pixel_near(&[100, 150, 200, 253], &[100, 150, 200, 255], 2, "rgba").is_ok());
        let err = assert_pixel_near(&[100, 150, 200, 255], &[103, 150, 200], 2, "diff")
            .expect_err("difference of 3 exceeds tol 2");
        assert!(err.contains("diff") && err.contains("[100, 150, 200, 255]"));
    }

    #[test]
    fn pixel_indexing_reads_expected_coordinates() {
        let mut rgba = vec![0u8; 4 * 4 * 4];
        rgba[(2 * 4 + 3) * 4..(2 * 4 + 3) * 4 + 4].copy_from_slice(&[10, 20, 30, 40]);
        assert_eq!(rgba_at(&rgba, 4, 3, 2), [10, 20, 30, 40]);

        let mut rgb = vec![0u8; 4 * 4 * 3];
        let rgb_off = (2 * 4 + 1) * 3;
        rgb[rgb_off..rgb_off + 3].copy_from_slice(&[7, 8, 9]);
        assert_eq!(rgb_at(&rgb, 4, 1, 2), [7, 8, 9]);
    }
}
