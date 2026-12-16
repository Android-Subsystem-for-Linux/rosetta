//! Portable Rosetta graphics contract probes runnable on both native Android and Linux guest:
//! `context_capacity`, `cross_group_image`, and `concurrent_pipe_latency`.

use crate::gl_sys::{LoadedEgl, LoadedGles, egl, gles};
use crate::stats::{BenchRecord, FNV1A_INIT, TimingStats, fnv1a64, fnv1a64_extend};
use std::ffi::CString;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use crate::cases_guest;

pub struct EglEnv {
    pub dpy: egl::types::EGLDisplay,
    pub cfg: egl::types::EGLConfig,
    pub es3: bool,
}

impl EglEnv {
    pub fn init_default(loaded: &LoadedEgl) -> Result<Self, String> {
        let e = &loaded.api;
        // SAFETY: `EGL_DEFAULT_DISPLAY` is null.
        let dpy = unsafe { e.GetDisplay(ptr::null_mut()) };
        if dpy.is_null() {
            return Err("eglGetDisplay(EGL_DEFAULT_DISPLAY) returned NO_DISPLAY".to_string());
        }
        let (mut major, mut minor) = (0, 0);
        // SAFETY: `dpy` is a live EGL display handle.
        if unsafe { e.Initialize(dpy, &raw mut major, &raw mut minor) } == egl::FALSE {
            // SAFETY: queries last EGL error on this thread.
            let err = unsafe { e.GetError() };
            return Err(format!("eglInitialize failed: 0x{err:x}"));
        }
        // SAFETY: selects OpenGL ES client API on this thread.
        let _ = unsafe { e.BindAPI(egl::OPENGL_ES_API) };

        let (cfg, es3) = choose_pbuffer_config(e, dpy)?;
        Ok(Self { dpy, cfg, es3 })
    }

    pub fn create_pbuffer(
        &self,
        loaded: &LoadedEgl,
        w: i32,
        h: i32,
    ) -> Result<egl::types::EGLSurface, String> {
        let attribs = [
            egl::WIDTH as egl::types::EGLint,
            w,
            egl::HEIGHT as egl::types::EGLint,
            h,
            egl::NONE as egl::types::EGLint,
        ];
        // SAFETY: `self.dpy` and `self.cfg` are initialized EGL handles.
        let surf = unsafe {
            loaded
                .api
                .CreatePbufferSurface(self.dpy, self.cfg, attribs.as_ptr())
        };
        if surf.is_null() {
            // SAFETY: queries last EGL error.
            let err = unsafe { loaded.api.GetError() };
            return Err(format!(
                "eglCreatePbufferSurface({w}x{h}) failed: 0x{err:x}"
            ));
        }
        Ok(surf)
    }

    pub fn create_context(
        &self,
        loaded: &LoadedEgl,
        share: egl::types::EGLContext,
    ) -> Result<egl::types::EGLContext, String> {
        let version = if self.es3 { 3 } else { 2 };
        let attribs = [
            egl::CONTEXT_CLIENT_VERSION as egl::types::EGLint,
            version,
            egl::NONE as egl::types::EGLint,
        ];
        // SAFETY: `self.dpy` and `self.cfg` are live; `share` is NO_CONTEXT or a live context.
        let ctx = unsafe {
            loaded
                .api
                .CreateContext(self.dpy, self.cfg, share, attribs.as_ptr())
        };
        if ctx.is_null() {
            // SAFETY: queries last EGL error.
            let err = unsafe { loaded.api.GetError() };
            return Err(format!("eglCreateContext(ES{version}) failed: 0x{err:x}"));
        }
        Ok(ctx)
    }
}

fn choose_pbuffer_config(
    e: &egl::Egl,
    dpy: egl::types::EGLDisplay,
) -> Result<(egl::types::EGLConfig, bool), String> {
    for (bit, is_es3) in [
        (egl::OPENGL_ES3_BIT as egl::types::EGLint, true),
        (egl::OPENGL_ES2_BIT as egl::types::EGLint, false),
    ] {
        let attribs = [
            egl::SURFACE_TYPE as egl::types::EGLint,
            egl::PBUFFER_BIT as egl::types::EGLint,
            egl::RENDERABLE_TYPE as egl::types::EGLint,
            bit,
            egl::RED_SIZE as egl::types::EGLint,
            8,
            egl::GREEN_SIZE as egl::types::EGLint,
            8,
            egl::BLUE_SIZE as egl::types::EGLint,
            8,
            egl::ALPHA_SIZE as egl::types::EGLint,
            8,
            egl::NONE as egl::types::EGLint,
        ];
        let mut cfg: egl::types::EGLConfig = ptr::null();
        let mut num = 0;
        // SAFETY: `dpy` is initialized and `attribs` is `EGL_NONE`-terminated.
        let ok = unsafe { e.ChooseConfig(dpy, attribs.as_ptr(), &raw mut cfg, 1, &raw mut num) };
        if ok != egl::FALSE && num > 0 && !cfg.is_null() {
            return Ok((cfg, is_es3));
        }
    }
    Err("eglChooseConfig found no RGBA8 pbuffer config".to_string())
}

pub fn compile_program(
    loaded: &LoadedGles,
    vs_src: &str,
    fs_src: &str,
) -> Result<gles::types::GLuint, String> {
    let g = &loaded.api;
    let vs = compile_shader(g, gles::VERTEX_SHADER, vs_src)?;
    let fs = match compile_shader(g, gles::FRAGMENT_SHADER, fs_src) {
        Ok(s) => s,
        Err(err) => {
            // SAFETY: deletes vertex shader on fragment compilation failure.
            unsafe { g.DeleteShader(vs) };
            return Err(err);
        }
    };
    // SAFETY: current GLES context is bound.
    let prog = unsafe {
        let p = g.CreateProgram();
        g.AttachShader(p, vs);
        g.AttachShader(p, fs);
        g.LinkProgram(p);
        g.DeleteShader(vs);
        g.DeleteShader(fs);
        p
    };
    let mut status: gles::types::GLint = 0;
    // SAFETY: queries link status of `prog`.
    unsafe { g.GetProgramiv(prog, gles::LINK_STATUS, &raw mut status) };
    if status == 0 {
        // SAFETY: deletes failed program handle.
        unsafe { g.DeleteProgram(prog) };
        return Err("glLinkProgram failed".to_string());
    }
    Ok(prog)
}

fn compile_shader(
    g: &gles::Gles2,
    kind: gles::types::GLenum,
    src: &str,
) -> Result<gles::types::GLuint, String> {
    let c_src = CString::new(src).map_err(|e| e.to_string())?;
    let ptr_src = c_src.as_ptr();
    // SAFETY: current GLES context is bound and `ptr_src` is NUL-terminated.
    let shader = unsafe {
        let s = g.CreateShader(kind);
        g.ShaderSource(s, 1, &raw const ptr_src, ptr::null());
        g.CompileShader(s);
        s
    };
    let mut status: gles::types::GLint = 0;
    // SAFETY: queries compile status of `shader`.
    unsafe { g.GetShaderiv(shader, gles::COMPILE_STATUS, &raw mut status) };
    if status == 0 {
        // SAFETY: deletes failed shader handle.
        unsafe { g.DeleteShader(shader) };
        return Err(format!("glCompileShader(0x{kind:x}) failed"));
    }
    Ok(shader)
}

pub fn create_rgba_fbo(
    loaded: &LoadedGles,
    w: i32,
    h: i32,
) -> Result<(gles::types::GLuint, gles::types::GLuint), String> {
    let g = &loaded.api;
    let (mut tex, mut fbo) = (0u32, 0u32);
    // SAFETY: current GLES context is bound.
    unsafe {
        g.GenTextures(1, &raw mut tex);
        g.BindTexture(gles::TEXTURE_2D, tex);
        g.TexParameteri(
            gles::TEXTURE_2D,
            gles::TEXTURE_MIN_FILTER,
            gles::LINEAR as i32,
        );
        g.TexParameteri(
            gles::TEXTURE_2D,
            gles::TEXTURE_MAG_FILTER,
            gles::LINEAR as i32,
        );
        g.TexParameteri(
            gles::TEXTURE_2D,
            gles::TEXTURE_WRAP_S,
            gles::CLAMP_TO_EDGE as i32,
        );
        g.TexParameteri(
            gles::TEXTURE_2D,
            gles::TEXTURE_WRAP_T,
            gles::CLAMP_TO_EDGE as i32,
        );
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

pub fn run_context_capacity(
    loaded_egl: &LoadedEgl,
    loaded_gles: &LoadedGles,
    env: &EglEnv,
    target: u32,
) -> BenchRecord {
    let case = "context_capacity";
    let e = &loaded_egl.api;
    let g = &loaded_gles.api;
    let mut live = Vec::with_capacity(target as usize);
    let mut samples_ns = Vec::with_capacity(target as usize);
    let mut checksum = FNV1A_INIT;
    let mut gl_errors = 0u32;
    let mut fail_msg: Option<String> = None;
    let start_all = Instant::now();

    for i in 0..target {
        let t0 = Instant::now();
        let surf = match env.create_pbuffer(loaded_egl, 32, 32) {
            Ok(s) => s,
            Err(err) => {
                fail_msg = Some(format!("ctx {i}: {err}"));
                break;
            }
        };
        let ctx = match env.create_context(loaded_egl, ptr::null()) {
            Ok(c) => c,
            Err(err) => {
                // SAFETY: destroys pbuffer created above.
                unsafe {
                    let _ = e.DestroySurface(env.dpy, surf);
                }
                fail_msg = Some(format!("ctx {i}: {err}"));
                break;
            }
        };
        // SAFETY: `surf` and `ctx` are live handles on `env.dpy`.
        if unsafe { e.MakeCurrent(env.dpy, surf, surf, ctx) } == egl::FALSE {
            // SAFETY: reads EGL error and cleans up handles.
            let err = unsafe {
                let code = e.GetError();
                let _ = e.DestroyContext(env.dpy, ctx);
                let _ = e.DestroySurface(env.dpy, surf);
                code
            };
            fail_msg = Some(format!("ctx {i}: eglMakeCurrent failed 0x{err:x}"));
            break;
        }
        let r = ((i * 5 + 17) & 0xff) as u8;
        let g_ch = ((i * 3 + 41) & 0xff) as u8;
        let b = (255u32.saturating_sub(i * 4) & 0xff) as u8;
        let mut px = [0u8; 4];
        // SAFETY: `ctx` is current on this thread with a 32x32 pbuffer.
        unsafe {
            g.Viewport(0, 0, 32, 32);
            g.ClearColor(
                f32::from(r) / 255.0,
                f32::from(g_ch) / 255.0,
                f32::from(b) / 255.0,
                1.0,
            );
            g.Clear(gles::COLOR_BUFFER_BIT);
            g.Finish();
            g.ReadPixels(
                16,
                16,
                1,
                1,
                gles::RGBA,
                gles::UNSIGNED_BYTE,
                px.as_mut_ptr().cast(),
            );
        }
        if px[0].abs_diff(r) > 2 || px[1].abs_diff(g_ch) > 2 || px[2].abs_diff(b) > 2 {
            gl_errors += 1;
            fail_msg = Some(format!(
                "ctx {i}: pixel mismatch got={px:?} want=[{r},{g_ch},{b},255]"
            ));
        }
        checksum = fnv1a64_extend(checksum, &px);
        gl_errors += loaded_gles.drain_errors();
        samples_ns.push(t0.elapsed().as_nanos() as u64);
        live.push((ctx, surf));
    }

    if let (Some(&(c0, s0)), Some(&(cl, sl))) = (live.first(), live.last()) {
        for (c, s) in [(c0, s0), (cl, sl)] {
            // SAFETY: re-binds surviving contexts while all remain alive.
            if unsafe { e.MakeCurrent(env.dpy, s, s, c) } != egl::FALSE {
                // SAFETY: verifies context still executes cleanly.
                unsafe { g.Finish() };
                gl_errors += loaded_gles.drain_errors();
            } else {
                gl_errors += 1;
            }
        }
    }

    let live_count = u32::try_from(live.len()).unwrap_or(u32::MAX);
    // SAFETY: unbinds and tears down all contexts and pbuffers.
    unsafe {
        let _ = e.MakeCurrent(env.dpy, ptr::null(), ptr::null(), ptr::null());
        for (ctx, surf) in live {
            let _ = e.DestroyContext(env.dpy, ctx);
            let _ = e.DestroySurface(env.dpy, surf);
        }
    }

    let ok = live_count == target && gl_errors == 0 && fail_msg.is_none();
    BenchRecord {
        case: case.to_string(),
        ok,
        checksum,
        timing: TimingStats::from_samples_ns(&samples_ns, start_all.elapsed().as_nanos() as u64),
        gl_errors,
        live_contexts: Some(live_count),
        target_contexts: Some(target),
        gbm_checksum: None,
        error: fail_msg,
    }
}

pub fn run_cross_group_image(
    loaded_egl: &LoadedEgl,
    loaded_gles: &LoadedGles,
    env: &EglEnv,
) -> BenchRecord {
    let case = "cross_group_image";
    if !loaded_egl.api.CreateImageKHR.is_loaded()
        || !loaded_egl.api.DestroyImageKHR.is_loaded()
        || !loaded_gles.api.EGLImageTargetTexture2DOES.is_loaded()
    {
        return BenchRecord::failure(
            case,
            "missing eglCreateImageKHR/eglDestroyImageKHR/glEGLImageTargetTexture2DOES",
        );
    }

    let t0 = Instant::now();
    let rec = match run_tex2d_cross_group(loaded_egl, loaded_gles, env) {
        Ok((checksum, gl_errors, samples_ns)) => BenchRecord {
            case: case.to_string(),
            ok: gl_errors == 0,
            checksum,
            timing: TimingStats::from_samples_ns(&samples_ns, t0.elapsed().as_nanos() as u64),
            gl_errors,
            live_contexts: None,
            target_contexts: None,
            gbm_checksum: None,
            error: None,
        },
        Err(err) => BenchRecord::failure(case, err),
    };

    #[cfg(target_os = "linux")]
    let rec = {
        let mut rec = rec;
        if rec.ok {
            match cases_guest::run_gbm_xrgb_cross_group(loaded_egl, loaded_gles, env) {
                Ok((gbm_sum, gbm_errs)) => {
                    rec.gbm_checksum = Some(gbm_sum);
                    rec.gl_errors += gbm_errs;
                    if gbm_errs != 0 {
                        rec.ok = false;
                        rec.error = Some(format!("gbm cross-group reported {gbm_errs} GL errors"));
                    }
                }
                Err(err) => {
                    rec.ok = false;
                    rec.gl_errors += 1;
                    rec.error = Some(format!("gbm xrgb8888 subtest failed: {err}"));
                }
            }
        }
        rec
    };

    rec
}

const TEX_VS: &str = concat!(
    "attribute vec2 a_pos;\n",
    "attribute vec2 a_uv;\n",
    "varying vec2 v_uv;\n",
    "void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }\n",
);

const TEX_FS: &str = concat!(
    "precision mediump float;\n",
    "varying vec2 v_uv;\n",
    "uniform sampler2D u_tex;\n",
    "void main() { gl_FragColor = texture2D(u_tex, v_uv); }\n",
);

fn run_tex2d_cross_group(
    loaded_egl: &LoadedEgl,
    loaded_gles: &LoadedGles,
    env: &EglEnv,
) -> Result<(u64, u32, Vec<u64>), String> {
    let e = &loaded_egl.api;
    let g = &loaded_gles.api;

    let surf_a = env.create_pbuffer(loaded_egl, 128, 128)?;
    let surf_b = env.create_pbuffer(loaded_egl, 128, 128)?;
    let ctx_a = env.create_context(loaded_egl, ptr::null())?;
    let ctx_b = env.create_context(loaded_egl, ptr::null())?;

    // Stress surfaceless pbuffer default-FBO RBO deferred deletion across independent share groups.
    let tmp_a = env.create_pbuffer(loaded_egl, 64, 64)?;
    let tmp_b = env.create_pbuffer(loaded_egl, 64, 64)?;
    // SAFETY: binds and destroys throwaway pbuffers in each share group.
    unsafe {
        let _ = e.MakeCurrent(env.dpy, tmp_a, tmp_a, ctx_a);
        g.Clear(gles::COLOR_BUFFER_BIT);
        let _ = e.MakeCurrent(env.dpy, tmp_b, tmp_b, ctx_b);
        g.Clear(gles::COLOR_BUFFER_BIT);
        let _ = e.MakeCurrent(env.dpy, surf_a, surf_a, ctx_a);
        let _ = e.DestroySurface(env.dpy, tmp_a);
        let _ = e.DestroySurface(env.dpy, tmp_b);
    }

    let (fbo_a, tex_a) = create_rgba_fbo(loaded_gles, 128, 128)?;
    // SAFETY: binds Group B to create consumer FBO and shader program.
    if unsafe { e.MakeCurrent(env.dpy, surf_b, surf_b, ctx_b) } == egl::FALSE {
        return Err("eglMakeCurrent(ctx_b) failed".to_string());
    }
    let (fbo_b, tex_b_dst) = create_rgba_fbo(loaded_gles, 128, 128)?;
    let prog_b = compile_program(loaded_gles, TEX_VS, TEX_FS)?;
    let mut tex_b_src = 0u32;
    // SAFETY: allocates texture handle in Group B.
    unsafe { g.GenTextures(1, &raw mut tex_b_src) };

    let mut gl_errors = 0u32;
    let mut samples_ns = Vec::with_capacity(8);
    let mut final_pixels = vec![0u8; 128 * 128 * 4];

    for iter in 0..8u32 {
        let t_iter = Instant::now();
        // SAFETY: switches to Group A and renders 4 RGB quadrants into `fbo_a`.
        if unsafe { e.MakeCurrent(env.dpy, surf_a, surf_a, ctx_a) } == egl::FALSE {
            return Err("eglMakeCurrent(ctx_a) failed".to_string());
        }
        draw_rgb_quadrants(g, fbo_a, 128, 128);
        // SAFETY: exports `tex_a` from Group A as a native EGLImageKHR.
        let img = unsafe {
            e.CreateImageKHR(
                env.dpy,
                ctx_a,
                egl::GL_TEXTURE_2D_KHR,
                tex_a as usize as egl::types::EGLClientBuffer,
                ptr::null(),
            )
        };
        if img.is_null() {
            // SAFETY: reads EGL error.
            let err = unsafe { e.GetError() };
            return Err(format!(
                "eglCreateImageKHR(EGL_GL_TEXTURE_2D_KHR) failed: 0x{err:x}"
            ));
        }
        let sync = create_fence_and_flush(loaded_egl, loaded_gles, env.dpy);
        gl_errors += loaded_gles.drain_errors();

        // SAFETY: switches to Group B and waits on fence before sampling `img`.
        if unsafe { e.MakeCurrent(env.dpy, surf_b, surf_b, ctx_b) } == egl::FALSE {
            return Err("eglMakeCurrent(ctx_b) failed".to_string());
        }
        wait_and_destroy_fence(loaded_egl, env.dpy, sync)?;
        sample_image_to_fbo(g, fbo_b, prog_b, tex_b_src, img, 128, 128);
        // SAFETY: reads back sampled 128x128 RGBA image from Group B.
        unsafe {
            g.ReadPixels(
                0,
                0,
                128,
                128,
                gles::RGBA,
                gles::UNSIGNED_BYTE,
                final_pixels.as_mut_ptr().cast(),
            );
            let _ = e.DestroyImageKHR(env.dpy, img);
        }
        gl_errors += loaded_gles.drain_errors();
        if iter == 7 {
            verify_rgb_quadrants(&final_pixels, 128, 128)?;
        }
        samples_ns.push(t_iter.elapsed().as_nanos() as u64);
    }

    // SAFETY: releases GLES and EGL objects cleanly in their owning contexts.
    unsafe {
        let _ = e.MakeCurrent(env.dpy, surf_b, surf_b, ctx_b);
        g.DeleteTextures(1, &raw const tex_b_src);
        g.DeleteTextures(1, &raw const tex_b_dst);
        g.DeleteFramebuffers(1, &raw const fbo_b);
        g.DeleteProgram(prog_b);
        let _ = e.MakeCurrent(env.dpy, surf_a, surf_a, ctx_a);
        g.DeleteTextures(1, &raw const tex_a);
        g.DeleteFramebuffers(1, &raw const fbo_a);
        let _ = e.MakeCurrent(env.dpy, ptr::null(), ptr::null(), ptr::null());
        let _ = e.DestroyContext(env.dpy, ctx_a);
        let _ = e.DestroyContext(env.dpy, ctx_b);
        let _ = e.DestroySurface(env.dpy, surf_a);
        let _ = e.DestroySurface(env.dpy, surf_b);
    }
    Ok((fnv1a64(&final_pixels), gl_errors, samples_ns))
}

fn draw_rgb_quadrants(g: &gles::Gles2, fbo: gles::types::GLuint, w: i32, h: i32) {
    let hw = w / 2;
    let hh = h / 2;
    // SAFETY: current context has valid `fbo` of size `(w, h)`.
    unsafe {
        g.BindFramebuffer(gles::FRAMEBUFFER, fbo);
        g.Viewport(0, 0, w, h);
        g.Enable(gles::SCISSOR_TEST);
        g.Scissor(0, 0, hw, hh);
        g.ClearColor(1.0, 0.0, 0.0, 1.0);
        g.Clear(gles::COLOR_BUFFER_BIT);
        g.Scissor(hw, 0, w - hw, hh);
        g.ClearColor(0.0, 1.0, 0.0, 1.0);
        g.Clear(gles::COLOR_BUFFER_BIT);
        g.Scissor(0, hh, hw, h - hh);
        g.ClearColor(0.0, 0.0, 1.0, 1.0);
        g.Clear(gles::COLOR_BUFFER_BIT);
        g.Scissor(hw, hh, w - hw, h - hh);
        g.ClearColor(1.0, 1.0, 1.0, 1.0);
        g.Clear(gles::COLOR_BUFFER_BIT);
        g.Disable(gles::SCISSOR_TEST);
    }
}

pub fn create_fence_and_flush(
    loaded_egl: &LoadedEgl,
    loaded_gles: &LoadedGles,
    dpy: egl::types::EGLDisplay,
) -> egl::types::EGLSyncKHR {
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
    dpy: egl::types::EGLDisplay,
    sync: egl::types::EGLSyncKHR,
) -> Result<(), String> {
    if sync.is_null() {
        return Ok(());
    }
    let e = &loaded_egl.api;
    let mut waited = false;
    if e.WaitSyncKHR.is_loaded() {
        // SAFETY: GPU-side cross-share-group wait in consumer context.
        if unsafe { e.WaitSyncKHR(dpy, sync, 0) } == egl::TRUE as i32 {
            waited = true;
        }
    }
    if !waited && e.ClientWaitSyncKHR.is_loaded() {
        // SAFETY: bounded fallback client wait if `eglWaitSyncKHR` is unavailable.
        let rc = unsafe {
            e.ClientWaitSyncKHR(dpy, sync, egl::SYNC_FLUSH_COMMANDS_BIT as i32, egl::FOREVER)
        };
        if rc != egl::CONDITION_SATISFIED as i32 {
            if e.DestroySyncKHR.is_loaded() {
                // SAFETY: cleans up sync object on error.
                unsafe {
                    let _ = e.DestroySyncKHR(dpy, sync);
                }
            }
            return Err(format!("eglClientWaitSyncKHR failed: 0x{rc:x}"));
        }
    }
    if e.DestroySyncKHR.is_loaded() {
        // SAFETY: releases sync object created by `eglCreateSyncKHR`.
        unsafe {
            let _ = e.DestroySyncKHR(dpy, sync);
        }
    }
    Ok(())
}

pub fn sample_image_to_fbo(
    g: &gles::Gles2,
    fbo: gles::types::GLuint,
    prog: gles::types::GLuint,
    tex: gles::types::GLuint,
    img: egl::types::EGLImageKHR,
    w: i32,
    h: i32,
) {
    let quad: [f32; 16] = [
        -1.0, -1.0, 0.0, 0.0, 1.0, -1.0, 1.0, 0.0, -1.0, 1.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0,
    ];
    // SAFETY: consumer context is current; samples `img` via `tex` into `fbo`.
    unsafe {
        g.BindFramebuffer(gles::FRAMEBUFFER, fbo);
        g.Viewport(0, 0, w, h);
        g.ActiveTexture(gles::TEXTURE0);
        g.BindTexture(gles::TEXTURE_2D, tex);
        g.TexParameteri(
            gles::TEXTURE_2D,
            gles::TEXTURE_MIN_FILTER,
            gles::NEAREST as i32,
        );
        g.TexParameteri(
            gles::TEXTURE_2D,
            gles::TEXTURE_MAG_FILTER,
            gles::NEAREST as i32,
        );
        g.TexParameteri(
            gles::TEXTURE_2D,
            gles::TEXTURE_WRAP_S,
            gles::CLAMP_TO_EDGE as i32,
        );
        g.TexParameteri(
            gles::TEXTURE_2D,
            gles::TEXTURE_WRAP_T,
            gles::CLAMP_TO_EDGE as i32,
        );
        g.EGLImageTargetTexture2DOES(gles::TEXTURE_2D, img);

        g.UseProgram(prog);
        let u_tex = g.GetUniformLocation(prog, c"u_tex".as_ptr());
        if u_tex >= 0 {
            g.Uniform1i(u_tex, 0);
        }
        let a_pos = g.GetAttribLocation(prog, c"a_pos".as_ptr());
        let a_uv = g.GetAttribLocation(prog, c"a_uv".as_ptr());
        g.BindBuffer(gles::ARRAY_BUFFER, 0);
        if a_pos >= 0 {
            let idx = a_pos as u32;
            g.EnableVertexAttribArray(idx);
            g.VertexAttribPointer(idx, 2, gles::FLOAT, gles::FALSE, 16, quad.as_ptr().cast());
        }
        if a_uv >= 0 {
            let idx = a_uv as u32;
            g.EnableVertexAttribArray(idx);
            g.VertexAttribPointer(
                idx,
                2,
                gles::FLOAT,
                gles::FALSE,
                16,
                quad.as_ptr().add(2).cast(),
            );
        }
        g.DrawArrays(gles::TRIANGLE_STRIP, 0, 4);
        g.Finish();
        if a_pos >= 0 {
            g.DisableVertexAttribArray(a_pos as u32);
        }
        if a_uv >= 0 {
            g.DisableVertexAttribArray(a_uv as u32);
        }
    }
}

fn verify_rgb_quadrants(pixels: &[u8], w: usize, h: usize) -> Result<(), String> {
    let at = |x: usize, y: usize| -> [u8; 4] {
        let off = (y * w + x) * 4;
        [
            pixels[off],
            pixels[off + 1],
            pixels[off + 2],
            pixels[off + 3],
        ]
    };
    let checks = [
        ("bottom-left(Red)", at(w / 4, h / 4), [255, 0, 0]),
        ("bottom-right(Green)", at(3 * w / 4, h / 4), [0, 255, 0]),
        ("top-left(Blue)", at(w / 4, 3 * h / 4), [0, 0, 255]),
        (
            "top-right(White)",
            at(3 * w / 4, 3 * h / 4),
            [255, 255, 255],
        ),
    ];
    for (name, got, want) in checks {
        if got[0].abs_diff(want[0]) > 2
            || got[1].abs_diff(want[1]) > 2
            || got[2].abs_diff(want[2]) > 2
        {
            return Err(format!("{name} mismatch: got={got:?} want={want:?}"));
        }
    }
    Ok(())
}

fn run_pipe_contender(
    loaded_egl: &'static LoadedEgl,
    loaded_gles: &'static LoadedGles,
    dpy_usize: usize,
    cfg_usize: usize,
    es3: bool,
    ready: &AtomicUsize,
    stop: &AtomicBool,
) -> Result<(), String> {
    let e = &loaded_egl.api;
    let g = &loaded_gles.api;
    let bg_env = EglEnv {
        dpy: dpy_usize as egl::types::EGLDisplay,
        cfg: cfg_usize as egl::types::EGLConfig,
        es3,
    };
    // SAFETY: binds OpenGL ES API on contender thread.
    unsafe {
        let _ = e.BindAPI(egl::OPENGL_ES_API);
    }
    let surf = bg_env.create_pbuffer(loaded_egl, 512, 512)?;
    let ctx = match bg_env.create_context(loaded_egl, ptr::null()) {
        Ok(c) => c,
        Err(err) => {
            // SAFETY: destroys pbuffer on context creation failure.
            unsafe {
                let _ = e.DestroySurface(bg_env.dpy, surf);
                let _ = e.ReleaseThread();
            }
            return Err(err);
        }
    };
    // SAFETY: binds contender context.
    if unsafe { e.MakeCurrent(bg_env.dpy, surf, surf, ctx) } == egl::FALSE {
        // SAFETY: cleans up context and surface on bind failure.
        unsafe {
            let _ = e.DestroyContext(bg_env.dpy, ctx);
            let _ = e.DestroySurface(bg_env.dpy, surf);
            let _ = e.ReleaseThread();
        }
        return Err("bg eglMakeCurrent failed".to_string());
    }
    let mut readbuf = vec![0u8; 512 * 512 * 4];
    let mut step = 0u32;
    let mut signaled = false;
    while !stop.load(Ordering::Relaxed) {
        let v = ((step & 0xff) as f32) / 255.0;
        // SAFETY: heavy draw + readback + finish contending the host GPU pipe.
        unsafe {
            g.Viewport(0, 0, 512, 512);
            g.ClearColor(v, 1.0 - v, 0.25, 1.0);
            g.Clear(gles::COLOR_BUFFER_BIT);
            g.Finish();
            g.ReadPixels(
                0,
                0,
                512,
                512,
                gles::RGBA,
                gles::UNSIGNED_BYTE,
                readbuf.as_mut_ptr().cast(),
            );
        }
        if !signaled {
            ready.fetch_add(1, Ordering::Release);
            signaled = true;
        }
        step = step.wrapping_add(1);
    }
    // SAFETY: tears down contender thread context and surface.
    unsafe {
        let _ = e.MakeCurrent(bg_env.dpy, ptr::null(), ptr::null(), ptr::null());
        let _ = e.DestroyContext(bg_env.dpy, ctx);
        let _ = e.DestroySurface(bg_env.dpy, surf);
        let _ = e.ReleaseThread();
    }
    Ok(())
}

fn join_contenders(
    stop: &AtomicBool,
    handles: Vec<thread::JoinHandle<Result<(), String>>>,
) -> Option<String> {
    stop.store(true, Ordering::Relaxed);
    let mut first_err: Option<String> = None;
    for h in handles {
        let err = match h.join() {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some(e),
            Err(_) => Some("background contender thread panicked".to_string()),
        };
        if first_err.is_none() {
            first_err = err;
        }
    }
    first_err
}

pub fn run_concurrent_pipe_latency(
    loaded_egl: &'static LoadedEgl,
    loaded_gles: &'static LoadedGles,
    env: &EglEnv,
    frames: u32,
) -> BenchRecord {
    const CONTENDERS: usize = 4;
    let case = "concurrent_pipe_latency";
    let dpy_usize = env.dpy as usize;
    let cfg_usize = env.cfg as usize;
    let es3 = env.es3;

    let ready = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let mut contenders = Vec::with_capacity(CONTENDERS);
    for _ in 0..CONTENDERS {
        let ready_bg = Arc::clone(&ready);
        let stop_bg = Arc::clone(&stop);
        contenders.push(thread::spawn(move || {
            let res = run_pipe_contender(
                loaded_egl,
                loaded_gles,
                dpy_usize,
                cfg_usize,
                es3,
                &ready_bg,
                &stop_bg,
            );
            if res.is_err() {
                ready_bg.fetch_add(1, Ordering::Release);
            }
            res
        }));
    }

    let wait_start = Instant::now();
    while ready.load(Ordering::Acquire) < CONTENDERS
        && wait_start.elapsed() < Duration::from_secs(5)
    {
        thread::sleep(Duration::from_millis(5));
    }

    let e = &loaded_egl.api;
    let g = &loaded_gles.api;
    let surf = match env.create_pbuffer(loaded_egl, 64, 64) {
        Ok(s) => s,
        Err(err) => {
            let _ = join_contenders(&stop, contenders);
            return BenchRecord::failure(case, err);
        }
    };
    let ctx = match env.create_context(loaded_egl, egl::NO_CONTEXT) {
        Ok(c) => c,
        Err(err) => {
            // SAFETY: destroys pbuffer on context failure.
            unsafe {
                let _ = e.DestroySurface(env.dpy, surf);
            }
            let _ = join_contenders(&stop, contenders);
            return BenchRecord::failure(case, err);
        }
    };
    // SAFETY: binds foreground context on main thread.
    if unsafe { e.MakeCurrent(env.dpy, surf, surf, ctx) } == egl::FALSE {
        // SAFETY: destroys foreground handles on bind failure.
        unsafe {
            let _ = e.DestroyContext(env.dpy, ctx);
            let _ = e.DestroySurface(env.dpy, surf);
        }
        let _ = join_contenders(&stop, contenders);
        return BenchRecord::failure(case, "fg eglMakeCurrent failed");
    }

    let mut samples_ns = Vec::with_capacity(frames as usize);
    let mut checksum = FNV1A_INIT;
    let mut px = [0u8; 4];
    let t_all = Instant::now();
    for i in 0..frames {
        let t0 = Instant::now();
        let c = ((i * 7 + 13) & 0xff) as u8;
        // SAFETY: lightweight clear + finish + 1x1 readback measuring cross-thread pipe wait.
        unsafe {
            g.Viewport(0, 0, 64, 64);
            g.ClearColor(f32::from(c) / 255.0, 0.5, 0.25, 1.0);
            g.Clear(gles::COLOR_BUFFER_BIT);
            g.Finish();
            g.ReadPixels(
                32,
                32,
                1,
                1,
                gles::RGBA,
                gles::UNSIGNED_BYTE,
                px.as_mut_ptr().cast(),
            );
        }
        samples_ns.push(t0.elapsed().as_nanos() as u64);
        checksum = fnv1a64_extend(checksum, &px);
    }
    let total_ns = t_all.elapsed().as_nanos() as u64;
    let gl_errors = loaded_gles.drain_errors();

    let bg_err = join_contenders(&stop, contenders);

    // SAFETY: cleans up foreground context and surface.
    unsafe {
        let _ = e.MakeCurrent(env.dpy, ptr::null(), ptr::null(), ptr::null());
        let _ = e.DestroyContext(env.dpy, ctx);
        let _ = e.DestroySurface(env.dpy, surf);
    }

    BenchRecord {
        case: case.to_string(),
        ok: gl_errors == 0 && bg_err.is_none(),
        checksum,
        timing: TimingStats::from_samples_ns(&samples_ns, total_ns),
        gl_errors,
        live_contexts: None,
        target_contexts: None,
        gbm_checksum: None,
        error: bg_err,
    }
}
