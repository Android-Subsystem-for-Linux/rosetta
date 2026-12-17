//! Linux guest-only direct `/dev/dri/card0` KMS scanout probes (`XRGB8888` & `ABGR8888`)
//! and 8x EGL mtrack leak cycles.

#![cfg(target_os = "linux")]

use crate::drm_kms::{KmsDisplay, gbm, load_gbm, sys as drm};
use crate::gl_helpers::{EglEnv, EglTarget, read_rgba};
use crate::gl_sys::{LoadedEgl, LoadedGles, egl, gles};
use crate::stats::{BenchRecord, TimingStats, fnv1a64};
use std::collections::HashMap;
use std::ffi::c_void;
use std::io::Write;
use std::ptr;
use std::time::Instant;

struct KmsLoop<'a> {
    e: &'a egl::Egl,
    g: &'a gles::Gles2,
    gbm_lib: &'a gbm::GbmLib,
    kms: &'a KmsDisplay,
    dpy: egl::types::EGLDisplay,
    egl_surf: egl::types::EGLSurface,
    gbm_surf: *mut gbm::gbm_surface,
    fourcc: u32,
}

impl KmsLoop<'_> {
    fn resolve_fb(
        &self,
        fb_cache: &mut HashMap<usize, u32>,
        bo: *mut gbm::gbm_bo,
    ) -> Result<u32, String> {
        let key = bo as usize;
        if let Some(&id) = fb_cache.get(&key) {
            return Ok(id);
        }
        // SAFETY: reads BO GEM handle and pitch for DRM_IOCTL_MODE_ADDFB2.
        let (handle, stride) = unsafe {
            (
                self.gbm_lib.gbm_bo_get_handle(bo).u32_,
                self.gbm_lib.gbm_bo_get_stride(bo),
            )
        };
        let (w, h) = (
            u32::from(self.kms.mode.hdisplay),
            u32::from(self.kms.mode.vdisplay),
        );
        let id = self.kms.add_fb2(w, h, self.fourcc, handle, stride)?;
        fb_cache.insert(key, id);
        Ok(id)
    }

    fn present_frame(
        &self,
        fb_cache: &mut HashMap<usize, u32>,
        prev_bo: *mut gbm::gbm_bo,
        f: u32,
        frames: u32,
        final_patch: &mut [u8],
    ) -> Result<*mut gbm::gbm_bo, String> {
        let (w, h) = (
            u32::from(self.kms.mode.hdisplay),
            u32::from(self.kms.mode.vdisplay),
        );
        let phase = ((f * 3) & 0xff) as f32 / 255.0;
        // SAFETY: renders frame into GBM window surface.
        unsafe {
            self.g.Viewport(0, 0, w as i32, h as i32);
            self.g.ClearColor(phase, 0.25, 1.0 - phase, 1.0);
            self.g.Clear(gles::COLOR_BUFFER_BIT);
        }
        if f + 1 == frames {
            read_rgba(
                self.g,
                (w / 2).saturating_sub(32) as i32,
                (h / 2).saturating_sub(32) as i32,
                64,
                64,
                final_patch,
            );
        }
        // SAFETY: swaps GBM EGL window surface.
        if unsafe { self.e.SwapBuffers(self.dpy, self.egl_surf) } == egl::FALSE {
            return Err(format!("eglSwapBuffers failed at frame {f}"));
        }
        // SAFETY: locks freshly swapped front BO from `gbm_surface`.
        let bo = unsafe { self.gbm_lib.gbm_surface_lock_front_buffer(self.gbm_surf) };
        if bo.is_null() {
            return Err(format!(
                "gbm_surface_lock_front_buffer returned null at frame {f}"
            ));
        }
        let flip = self.resolve_fb(fb_cache, bo).and_then(|fb_id| {
            if f == 0 {
                self.kms.set_crtc(fb_id)
            } else {
                self.kms.page_flip_and_wait(fb_id, u64::from(f), 3000)
            }
        });
        if let Err(err) = flip {
            // SAFETY: releases locked BO on add_fb2 or flip failure.
            unsafe { self.gbm_lib.gbm_surface_release_buffer(self.gbm_surf, bo) };
            return Err(err);
        }
        if !prev_bo.is_null() {
            // SAFETY: releases previous front buffer now that flip completed.
            unsafe {
                self.gbm_lib
                    .gbm_surface_release_buffer(self.gbm_surf, prev_bo);
            }
        }
        Ok(bo)
    }

    fn run(&self, case: &str, frames: u32) -> Result<(Vec<u8>, Vec<u64>, u64), String> {
        let mut fb_cache: HashMap<usize, u32> = HashMap::new();
        let mut prev_bo: *mut gbm::gbm_bo = ptr::null_mut();
        let mut samples_ns = Vec::with_capacity(frames as usize);
        let mut final_patch = vec![0u8; 64 * 64 * 4];
        let t_all = Instant::now();
        let mut loop_err = None;

        for f in 0..frames {
            let t0 = Instant::now();
            match self.present_frame(&mut fb_cache, prev_bo, f, frames, &mut final_patch) {
                Ok(bo) => prev_bo = bo,
                Err(err) => {
                    loop_err = Some(err);
                    break;
                }
            }
            if f == 5 {
                let _ = writeln!(std::io::stderr(), "KMS_ACTIVE {case}");
                let _ = std::io::stderr().flush();
            }
            samples_ns.push(t0.elapsed().as_nanos() as u64);
        }

        let total_ns = t_all.elapsed().as_nanos() as u64;
        if !prev_bo.is_null() {
            // SAFETY: releases final locked front buffer before tearing down surface.
            unsafe {
                self.gbm_lib
                    .gbm_surface_release_buffer(self.gbm_surf, prev_bo);
            }
        }
        for (_, fb_id) in fb_cache {
            self.kms.rm_fb(fb_id);
        }
        if let Some(err) = loop_err {
            return Err(err);
        }
        Ok((final_patch, samples_ns, total_ns))
    }
}

pub fn run_kms_scanout(
    loaded_egl: &LoadedEgl,
    loaded_gles: &LoadedGles,
    case: &str,
    fourcc: u32,
    frames: u32,
) -> BenchRecord {
    match run_kms_scanout_inner(loaded_egl, loaded_gles, case, fourcc, frames) {
        Ok(rec) => rec,
        Err(err) => BenchRecord::failure(case, err),
    }
}

fn create_gbm_egl_surface(
    e: &egl::Egl,
    env: &EglEnv,
    gbm_surf: *mut gbm::gbm_surface,
) -> Result<egl::types::EGLSurface, String> {
    let surf = if e.CreatePlatformWindowSurfaceEXT.is_loaded() {
        // SAFETY: creates platform GBM window surface.
        unsafe {
            e.CreatePlatformWindowSurfaceEXT(
                env.dpy,
                env.cfg,
                gbm_surf.cast::<c_void>(),
                ptr::null(),
            )
        }
    } else {
        // SAFETY: fallback to legacy `eglCreateWindowSurface`.
        unsafe { e.CreateWindowSurface(env.dpy, env.cfg, gbm_surf.cast::<c_void>(), ptr::null()) }
    };
    if surf.is_null() {
        // SAFETY: queries last EGL error.
        let err = unsafe { e.GetError() };
        return Err(format!("eglCreateWindowSurface(GBM) failed: 0x{err:x}"));
    }
    Ok(surf)
}

fn run_kms_scanout_inner(
    loaded_egl: &LoadedEgl,
    loaded_gles: &LoadedGles,
    case: &str,
    fourcc: u32,
    frames: u32,
) -> Result<BenchRecord, String> {
    let gbm_lib = load_gbm()?;
    let kms = KmsDisplay::open_card0()?;
    let (w, h) = (u32::from(kms.mode.hdisplay), u32::from(kms.mode.vdisplay));
    // SAFETY: creates GBM device and scanout surface matching active virtual DRM mode.
    let gbm_dev = unsafe { gbm_lib.gbm_create_device(kms.raw_fd()) };
    if gbm_dev.is_null() {
        return Err("gbm_create_device(/dev/dri/card0) failed".to_string());
    }
    // SAFETY: allocates GBM scanout surface for `fourcc`.
    let gbm_surf = unsafe {
        gbm_lib.gbm_surface_create(
            gbm_dev,
            w,
            h,
            fourcc,
            gbm::gbm_bo_flags_GBM_BO_USE_SCANOUT | gbm::gbm_bo_flags_GBM_BO_USE_RENDERING,
        )
    };
    if gbm_surf.is_null() {
        // SAFETY: tears down GBM device on failure.
        unsafe { gbm_lib.gbm_device_destroy(gbm_dev) };
        return Err(format!("gbm_surface_create({w}x{h}, 0x{fourcc:x}) failed"));
    }

    let env = EglEnv::init(loaded_egl, EglTarget::Gbm(gbm_dev.cast()))?;
    let egl_surf = create_gbm_egl_surface(&loaded_egl.api, &env, gbm_surf)?;
    let ctx = env.create_context(loaded_egl, ptr::null())?;
    env.make_current(loaded_egl, egl_surf, ctx, "eglMakeCurrent(GBM)")?;

    let kms_loop = KmsLoop {
        e: &loaded_egl.api,
        g: &loaded_gles.api,
        gbm_lib: &gbm_lib,
        kms: &kms,
        dpy: env.dpy,
        egl_surf,
        gbm_surf,
        fourcc,
    };
    let frame_res = kms_loop.run(case, frames);
    let gl_errors = loaded_gles.drain_errors();

    env.unbind(loaded_egl);
    env.destroy_pair(loaded_egl, egl_surf, ctx);
    // SAFETY: releases GBM surface and device after EGL teardown.
    unsafe {
        gbm_lib.gbm_surface_destroy(gbm_surf);
        gbm_lib.gbm_device_destroy(gbm_dev);
    }

    let (final_patch, samples_ns, total_ns) = frame_res?;
    Ok(BenchRecord::completed(
        case,
        fnv1a64(&final_patch),
        TimingStats::from_samples_ns(&samples_ns, total_ns),
        gl_errors,
        None,
    ))
}

pub fn run_leak_cycles(
    loaded_egl: &LoadedEgl,
    loaded_gles: &LoadedGles,
    cycles: u32,
) -> Result<(), String> {
    for c in 0..cycles {
        let rec = run_kms_scanout_inner(
            loaded_egl,
            loaded_gles,
            &format!("leak_cycle_{c}"),
            drm::GFXBENCH_DRM_FORMAT_XRGB8888,
            3,
        )?;
        if !rec.ok {
            return Err(format!("leak cycle {c} failed: {:?}", rec.error));
        }
    }
    Ok(())
}

pub fn run_kms_xrgb(loaded_egl: &LoadedEgl, loaded_gles: &LoadedGles, frames: u32) -> BenchRecord {
    run_kms_scanout(
        loaded_egl,
        loaded_gles,
        "kms_scanout_xrgb8888",
        drm::GFXBENCH_DRM_FORMAT_XRGB8888,
        frames,
    )
}

pub fn run_kms_abgr(loaded_egl: &LoadedEgl, loaded_gles: &LoadedGles, frames: u32) -> BenchRecord {
    run_kms_scanout(
        loaded_egl,
        loaded_gles,
        "kms_scanout_abgr8888",
        drm::GFXBENCH_DRM_FORMAT_ABGR8888,
        frames,
    )
}
