//! Portable Rosetta graphics contract probes runnable on both native Android and Linux guest:
//! `context_capacity`, `cross_group_image`, and `concurrent_pipe_latency`.

#[cfg(target_os = "linux")]
use crate::cases_guest;
use crate::gl_helpers::{
    EglEnv, assert_pixel_near, compile_quad_program, create_fence_and_flush, create_rgba_fbo,
    read_rgba, rgba_at, sample_image_to_fbo, wait_and_destroy_fence,
};
use crate::gl_sys::{LoadedEgl, LoadedGles, egl, gles};
use crate::stats::{BenchRecord, FNV1A_INIT, TimingStats, fnv1a64, fnv1a64_extend};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

fn verify_surviving_contexts(
    loaded_egl: &LoadedEgl,
    loaded_gles: &LoadedGles,
    env: &EglEnv,
    live: &[(egl::types::EGLContext, egl::types::EGLSurface)],
) -> u32 {
    let mut errs = 0u32;
    if let (Some(&(c0, s0)), Some(&(cl, sl))) = (live.first(), live.last()) {
        for (c, s) in [(c0, s0), (cl, sl)] {
            if env.make_current(loaded_egl, s, c, "eglMakeCurrent").is_ok() {
                // SAFETY: verifies surviving context still executes cleanly.
                unsafe { loaded_gles.api.Finish() };
                errs += loaded_gles.drain_errors();
            } else {
                errs += 1;
            }
        }
    }
    errs
}

pub fn run_context_capacity(
    loaded_egl: &LoadedEgl,
    loaded_gles: &LoadedGles,
    env: &EglEnv,
    target: u32,
) -> BenchRecord {
    let case = "context_capacity";
    let g = &loaded_gles.api;
    let mut live = Vec::with_capacity(target as usize);
    let mut samples_ns = Vec::with_capacity(target as usize);
    let mut checksum = FNV1A_INIT;
    let mut gl_errors = 0u32;
    let mut fail_msg: Option<String> = None;
    let start_all = Instant::now();

    for i in 0..target {
        let t0 = Instant::now();
        let (surf, ctx) = match env.create_bound_pbuffer_context(loaded_egl, 32, 32) {
            Ok(pair) => pair,
            Err(err) => {
                fail_msg = Some(format!("ctx {i}: {err}"));
                break;
            }
        };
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
        }
        read_rgba(g, 16, 16, 1, 1, &mut px);
        if let Err(err) =
            assert_pixel_near(&px, &[r, g_ch, b], 2, &format!("ctx {i}: pixel mismatch"))
        {
            gl_errors += 1;
            fail_msg = Some(err);
        }
        checksum = fnv1a64_extend(checksum, &px);
        gl_errors += loaded_gles.drain_errors();
        samples_ns.push(t0.elapsed().as_nanos() as u64);
        live.push((ctx, surf));
    }

    gl_errors += verify_surviving_contexts(loaded_egl, loaded_gles, env, &live);
    let live_count = u32::try_from(live.len()).unwrap_or(u32::MAX);
    env.unbind(loaded_egl);
    for (ctx, surf) in live {
        env.destroy_pair(loaded_egl, surf, ctx);
    }

    let mut rec = BenchRecord::completed(
        case,
        checksum,
        TimingStats::from_samples_ns(&samples_ns, start_all.elapsed().as_nanos() as u64),
        gl_errors,
        fail_msg,
    );
    rec.ok = rec.ok && live_count == target;
    rec.live_contexts = Some(live_count);
    rec.target_contexts = Some(target);
    rec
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
        Ok((checksum, gl_errors, samples_ns)) => BenchRecord::completed(
            case,
            checksum,
            TimingStats::from_samples_ns(&samples_ns, t0.elapsed().as_nanos() as u64),
            gl_errors,
            None,
        ),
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

fn churn_throwaway_pbuffers(
    loaded_egl: &LoadedEgl,
    g: &gles::Gles2,
    env: &EglEnv,
    surf_a: egl::types::EGLSurface,
    ctx_a: egl::types::EGLContext,
    ctx_b: egl::types::EGLContext,
) -> Result<(), String> {
    let e = &loaded_egl.api;
    let tmp_a = env.create_pbuffer(loaded_egl, 64, 64)?;
    let tmp_b = env.create_pbuffer(loaded_egl, 64, 64)?;
    // SAFETY: stresses surfaceless pbuffer default-FBO RBO deferred deletion across share groups.
    unsafe {
        let _ = e.MakeCurrent(env.dpy, tmp_a, tmp_a, ctx_a);
        g.Clear(gles::COLOR_BUFFER_BIT);
        let _ = e.MakeCurrent(env.dpy, tmp_b, tmp_b, ctx_b);
        g.Clear(gles::COLOR_BUFFER_BIT);
        let _ = e.MakeCurrent(env.dpy, surf_a, surf_a, ctx_a);
        let _ = e.DestroySurface(env.dpy, tmp_a);
        let _ = e.DestroySurface(env.dpy, tmp_b);
    }
    Ok(())
}

fn export_tex2d_image(
    e: &egl::Egl,
    dpy: egl::types::EGLDisplay,
    ctx: egl::types::EGLContext,
    tex: gles::types::GLuint,
) -> Result<egl::types::EGLImageKHR, String> {
    // SAFETY: exports `tex` from `ctx` as a native `EGLImageKHR`.
    let img = unsafe {
        e.CreateImageKHR(
            dpy,
            ctx,
            egl::GL_TEXTURE_2D_KHR,
            tex as usize as egl::types::EGLClientBuffer,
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
    Ok(img)
}

fn run_tex2d_cross_group(
    loaded_egl: &LoadedEgl,
    loaded_gles: &LoadedGles,
    env: &EglEnv,
) -> Result<(u64, u32, Vec<u64>), String> {
    let e = &loaded_egl.api;
    let g = &loaded_gles.api;

    let (surf_a, ctx_a) = env.create_pbuffer_context(loaded_egl, 128, 128)?;
    let (surf_b, ctx_b) = env.create_pbuffer_context(loaded_egl, 128, 128)?;
    churn_throwaway_pbuffers(loaded_egl, g, env, surf_a, ctx_a, ctx_b)?;

    let (fbo_a, tex_a) = create_rgba_fbo(loaded_gles, 128, 128)?;
    env.make_current(loaded_egl, surf_b, ctx_b, "eglMakeCurrent(ctx_b)")?;
    let (fbo_b, tex_b_dst) = create_rgba_fbo(loaded_gles, 128, 128)?;
    let prog_b = compile_quad_program(loaded_gles)?;
    let mut tex_b_src = 0u32;
    // SAFETY: allocates texture handle in Group B.
    unsafe { g.GenTextures(1, &raw mut tex_b_src) };

    let mut gl_errors = 0u32;
    let mut samples_ns = Vec::with_capacity(8);
    let mut final_pixels = vec![0u8; 128 * 128 * 4];

    for iter in 0..8u32 {
        let t_iter = Instant::now();
        env.make_current(loaded_egl, surf_a, ctx_a, "eglMakeCurrent(ctx_a)")?;
        draw_rgb_quadrants(g, fbo_a, 128, 128);
        let img = export_tex2d_image(e, env.dpy, ctx_a, tex_a)?;
        let sync = create_fence_and_flush(loaded_egl, loaded_gles, env.dpy);
        gl_errors += loaded_gles.drain_errors();

        env.make_current(loaded_egl, surf_b, ctx_b, "eglMakeCurrent(ctx_b)")?;
        wait_and_destroy_fence(loaded_egl, env.dpy, sync)?;
        sample_image_to_fbo(
            g,
            fbo_b,
            prog_b,
            tex_b_src,
            img,
            (128, 128),
            &mut final_pixels,
        );
        // SAFETY: destroys EGLImage after Group B sampling completes.
        unsafe {
            let _ = e.DestroyImageKHR(env.dpy, img);
        }
        gl_errors += loaded_gles.drain_errors();
        if iter == 7 {
            verify_rgb_quadrants(&final_pixels, 128, 128)?;
        }
        samples_ns.push(t_iter.elapsed().as_nanos() as u64);
    }

    // SAFETY: releases GLES objects in their owning contexts.
    unsafe {
        let _ = e.MakeCurrent(env.dpy, surf_b, surf_b, ctx_b);
        g.DeleteTextures(1, &raw const tex_b_src);
        g.DeleteTextures(1, &raw const tex_b_dst);
        g.DeleteFramebuffers(1, &raw const fbo_b);
        g.DeleteProgram(prog_b);
        let _ = e.MakeCurrent(env.dpy, surf_a, surf_a, ctx_a);
        g.DeleteTextures(1, &raw const tex_a);
        g.DeleteFramebuffers(1, &raw const fbo_a);
    }
    env.unbind(loaded_egl);
    env.destroy_pair(loaded_egl, surf_a, ctx_a);
    env.destroy_pair(loaded_egl, surf_b, ctx_b);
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
        for (sx, sy, sw, sh, r, gr, b) in [
            (0, 0, hw, hh, 1.0, 0.0, 0.0),
            (hw, 0, w - hw, hh, 0.0, 1.0, 0.0),
            (0, hh, hw, h - hh, 0.0, 0.0, 1.0),
            (hw, hh, w - hw, h - hh, 1.0, 1.0, 1.0),
        ] {
            g.Scissor(sx, sy, sw, sh);
            g.ClearColor(r, gr, b, 1.0);
            g.Clear(gles::COLOR_BUFFER_BIT);
        }
        g.Disable(gles::SCISSOR_TEST);
    }
}

fn verify_rgb_quadrants(pixels: &[u8], w: usize, h: usize) -> Result<(), String> {
    for (name, x, y, want) in [
        ("bottom-left(Red)", w / 4, h / 4, [255, 0, 0]),
        ("bottom-right(Green)", 3 * w / 4, h / 4, [0, 255, 0]),
        ("top-left(Blue)", w / 4, 3 * h / 4, [0, 0, 255]),
        ("top-right(White)", 3 * w / 4, 3 * h / 4, [255, 255, 255]),
    ] {
        assert_pixel_near(
            &rgba_at(pixels, w, x, y),
            &want,
            2,
            &format!("{name} mismatch"),
        )?;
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
    let (surf, ctx) = match bg_env.create_bound_pbuffer_context(loaded_egl, 512, 512) {
        Ok(pair) => pair,
        Err(err) => {
            // SAFETY: releases thread-local EGL state on setup failure.
            unsafe {
                let _ = e.ReleaseThread();
            }
            return Err(format!("bg {err}"));
        }
    };
    let mut readbuf = vec![0u8; 512 * 512 * 4];
    let mut step = 0u32;
    let mut signaled = false;
    while !stop.load(Ordering::Relaxed) {
        let v = ((step & 0xff) as f32) / 255.0;
        // SAFETY: heavy draw + finish + readback contending the host GPU pipe.
        unsafe {
            g.Viewport(0, 0, 512, 512);
            g.ClearColor(v, 1.0 - v, 0.25, 1.0);
            g.Clear(gles::COLOR_BUFFER_BIT);
            g.Finish();
        }
        read_rgba(g, 0, 0, 512, 512, &mut readbuf);
        if !signaled {
            ready.fetch_add(1, Ordering::Release);
            signaled = true;
        }
        step = step.wrapping_add(1);
    }
    bg_env.unbind(loaded_egl);
    bg_env.destroy_pair(loaded_egl, surf, ctx);
    // SAFETY: releases thread-local EGL state.
    unsafe {
        let _ = e.ReleaseThread();
    }
    Ok(())
}

fn spawn_contenders(
    loaded_egl: &'static LoadedEgl,
    loaded_gles: &'static LoadedGles,
    env: &EglEnv,
    count: usize,
    ready: &Arc<AtomicUsize>,
    stop: &Arc<AtomicBool>,
) -> Vec<thread::JoinHandle<Result<(), String>>> {
    let (dpy_usize, cfg_usize, es3) = (env.dpy as usize, env.cfg as usize, env.es3);
    (0..count)
        .map(|_| {
            let ready_bg = Arc::clone(ready);
            let stop_bg = Arc::clone(stop);
            thread::spawn(move || {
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
            })
        })
        .collect()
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
    let ready = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let contenders = spawn_contenders(loaded_egl, loaded_gles, env, CONTENDERS, &ready, &stop);

    let wait_start = Instant::now();
    while ready.load(Ordering::Acquire) < CONTENDERS
        && wait_start.elapsed() < Duration::from_secs(5)
    {
        thread::sleep(Duration::from_millis(5));
    }

    let g = &loaded_gles.api;
    let (surf, ctx) = match env.create_bound_pbuffer_context(loaded_egl, 64, 64) {
        Ok(pair) => pair,
        Err(err) => {
            let _ = join_contenders(&stop, contenders);
            return BenchRecord::failure(case, format!("fg {err}"));
        }
    };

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
        }
        read_rgba(g, 32, 32, 1, 1, &mut px);
        samples_ns.push(t0.elapsed().as_nanos() as u64);
        checksum = fnv1a64_extend(checksum, &px);
    }
    let total_ns = t_all.elapsed().as_nanos() as u64;
    let gl_errors = loaded_gles.drain_errors();
    let bg_err = join_contenders(&stop, contenders);

    env.unbind(loaded_egl);
    env.destroy_pair(loaded_egl, surf, ctx);

    BenchRecord::completed(
        case,
        checksum,
        TimingStats::from_samples_ns(&samples_ns, total_ns),
        gl_errors,
        bg_err,
    )
}
