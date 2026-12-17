//! Linux guest-only Rosetta contract probes: GBM `XRGB8888` cross-group + CPU map,
//! Desktop GL MobileGlues QtQuick `_14`/`_23` GLSL 150, direct `/dev/dri/card0` KMS scanout
//! (`XRGB8888` & `ABGR8888`), and 8x EGL mtrack leak cycles.

#![cfg(target_os = "linux")]

use crate::cases_core::{
    EglEnv, compile_program, create_fence_and_flush, create_rgba_fbo, sample_image_to_fbo,
    wait_and_destroy_fence,
};
use crate::drm_kms::{KmsDisplay, gbm, load_gbm, sys as drm};
use crate::gl_sys::{LoadedDesktopGl, LoadedEgl, LoadedGles, egl, gl, gles};
use crate::stats::{BenchRecord, TimingStats, fnv1a64};
use std::collections::HashMap;
use std::ffi::{CString, c_void};
use std::io::Write;
use std::ptr;
use std::time::Instant;

const GBM_TEX_VS: &str = concat!(
    "attribute vec2 a_pos;\n",
    "attribute vec2 a_uv;\n",
    "varying vec2 v_uv;\n",
    "void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }\n",
);

const GBM_TEX_FS: &str = concat!(
    "precision mediump float;\n",
    "varying vec2 v_uv;\n",
    "uniform sampler2D u_tex;\n",
    "void main() { gl_FragColor = texture2D(u_tex, v_uv); }\n",
);

pub fn run_gbm_xrgb_cross_group(
    loaded_egl: &LoadedEgl,
    loaded_gles: &LoadedGles,
    env: &EglEnv,
) -> Result<(u64, u32), String> {
    let gbm_lib = load_gbm()?;
    let drm_path = CString::new("/dev/dri/card0").map_err(|e| e.to_string())?;
    // SAFETY: `drm_path` is NUL-terminated.
    let drm_fd = unsafe { libc::open(drm_path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
    if drm_fd < 0 {
        return Err(format!(
            "open /dev/dri/card0 failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: `drm_fd` is a live `/dev/dri/card0` descriptor.
    let gbm_dev = unsafe { gbm_lib.gbm_create_device(drm_fd) };
    if gbm_dev.is_null() {
        // SAFETY: closes owned DRM FD on failure.
        unsafe { libc::close(drm_fd) };
        return Err("gbm_create_device failed".to_string());
    }

    let res = run_gbm_xrgb_inner(loaded_egl, loaded_gles, env, &gbm_lib, gbm_dev);
    // SAFETY: tears down GBM device and closes DRM FD.
    unsafe {
        gbm_lib.gbm_device_destroy(gbm_dev);
        libc::close(drm_fd);
    }
    res
}

fn run_gbm_xrgb_inner(
    loaded_egl: &LoadedEgl,
    loaded_gles: &LoadedGles,
    env: &EglEnv,
    gbm_lib: &gbm::GbmLib,
    gbm_dev: *mut gbm::gbm_device,
) -> Result<(u64, u32), String> {
    const W: u32 = 128;
    const H: u32 = 128;
    let e = &loaded_egl.api;
    let g = &loaded_gles.api;

    // SAFETY: allocates linear 128x128 XRGB8888 BO for CPU write + cross-group GPU sample + CPU readback.
    let bo = unsafe {
        gbm_lib.gbm_bo_create(
            gbm_dev,
            W,
            H,
            drm::GFXBENCH_DRM_FORMAT_XRGB8888,
            gbm::gbm_bo_flags_GBM_BO_USE_RENDERING | gbm::gbm_bo_flags_GBM_BO_USE_LINEAR,
        )
    };
    if bo.is_null() {
        return Err("gbm_bo_create(XRGB8888) returned null".to_string());
    }

    // 1. CPU write via `gbm_bo_map(WRITE)` using DRM_FORMAT_XRGB8888 little-endian [B,G,R,X].
    let mut stride = 0u32;
    let mut map_data = ptr::null_mut();
    // SAFETY: maps full BO for CPU write transfer.
    let mapped = unsafe {
        gbm_lib.gbm_bo_map(
            bo,
            0,
            0,
            W,
            H,
            gbm::gbm_bo_transfer_flags_GBM_BO_TRANSFER_WRITE,
            &raw mut stride,
            &raw mut map_data,
        )
    };
    if mapped.is_null() {
        // SAFETY: destroys BO on map failure.
        unsafe { gbm_lib.gbm_bo_destroy(bo) };
        return Err("gbm_bo_map(WRITE) failed".to_string());
    }
    if stride < W * 4 {
        // SAFETY: unmaps and destroys BO when driver reports undersized pitch.
        unsafe {
            gbm_lib.gbm_bo_unmap(bo, map_data);
            gbm_lib.gbm_bo_destroy(bo);
        }
        return Err(format!("gbm_bo_map(WRITE) stride {stride} < {}", W * 4));
    }
    for y in 0..H {
        for x in 0..W {
            let bgra: [u8; 4] = if y < H / 2 {
                if x < W / 2 {
                    [0, 0, 255, 255] // Red in XRGB8888 [B,G,R,X]
                } else {
                    [255, 0, 0, 255] // Blue in XRGB8888 [B,G,R,X]
                }
            } else {
                [255, 255, 255, 255]
            };
            let off = (y as usize) * (stride as usize) + (x as usize) * 4;
            // SAFETY: `(x, y)` lies strictly inside `W x H` with pitch `stride`.
            unsafe {
                ptr::copy_nonoverlapping(bgra.as_ptr(), mapped.cast::<u8>().add(off), 4);
            }
        }
    }
    // SAFETY: unmaps BO and flushes `TRANSFER_TO_HOST`.
    unsafe { gbm_lib.gbm_bo_unmap(bo, map_data) };

    // SAFETY: exports PRIME dma-buf FD and stride for EGL_LINUX_DMA_BUF_EXT import.
    let (dmabuf_fd, bo_stride) =
        unsafe { (gbm_lib.gbm_bo_get_fd(bo), gbm_lib.gbm_bo_get_stride(bo)) };
    if dmabuf_fd < 0 {
        // SAFETY: destroys BO on export failure.
        unsafe { gbm_lib.gbm_bo_destroy(bo) };
        return Err("gbm_bo_get_fd failed".to_string());
    }

    let img_attribs = [
        egl::WIDTH as egl::types::EGLint,
        W as i32,
        egl::HEIGHT as egl::types::EGLint,
        H as i32,
        egl::LINUX_DRM_FOURCC_EXT as egl::types::EGLint,
        drm::GFXBENCH_DRM_FORMAT_XRGB8888 as i32,
        egl::DMA_BUF_PLANE0_FD_EXT as egl::types::EGLint,
        dmabuf_fd,
        egl::DMA_BUF_PLANE0_OFFSET_EXT as egl::types::EGLint,
        0,
        egl::DMA_BUF_PLANE0_PITCH_EXT as egl::types::EGLint,
        bo_stride as i32,
        egl::NONE as egl::types::EGLint,
    ];
    // SAFETY: imports dma-buf as EGLImageKHR on `env.dpy`, then closes caller FD.
    let img = unsafe {
        let image = e.CreateImageKHR(
            env.dpy,
            ptr::null(),
            egl::LINUX_DMA_BUF_EXT,
            ptr::null(),
            img_attribs.as_ptr(),
        );
        libc::close(dmabuf_fd);
        image
    };
    if img.is_null() {
        // SAFETY: destroys BO and reads EGL error.
        let err = unsafe {
            gbm_lib.gbm_bo_destroy(bo);
            e.GetError()
        };
        return Err(format!(
            "eglCreateImageKHR(LINUX_DMA_BUF XRGB8888) failed: 0x{err:x}"
        ));
    }

    let surf_a = env.create_pbuffer(loaded_egl, 128, 128)?;
    let surf_b = env.create_pbuffer(loaded_egl, 128, 128)?;
    let ctx_a = env.create_context(loaded_egl, ptr::null())?;
    let ctx_b = env.create_context(loaded_egl, ptr::null())?;

    // 2. Group A binds `img` via FBO and paints top-left quadrant pure Green.
    // SAFETY: binds Group A context.
    if unsafe { e.MakeCurrent(env.dpy, surf_a, surf_a, ctx_a) } == egl::FALSE {
        return Err("gbm test eglMakeCurrent(ctx_a) failed".to_string());
    }
    let (mut tex_a, mut fbo_a) = (0u32, 0u32);
    // SAFETY: binds dma-buf EGLImage as FBO attachment in Group A and draws Green quadrant.
    unsafe {
        g.GenTextures(1, &raw mut tex_a);
        g.BindTexture(gles::TEXTURE_2D, tex_a);
        g.EGLImageTargetTexture2DOES(gles::TEXTURE_2D, img);
        g.GenFramebuffers(1, &raw mut fbo_a);
        g.BindFramebuffer(gles::FRAMEBUFFER, fbo_a);
        g.FramebufferTexture2D(
            gles::FRAMEBUFFER,
            gles::COLOR_ATTACHMENT0,
            gles::TEXTURE_2D,
            tex_a,
            0,
        );
        g.Viewport(0, 0, W as i32, H as i32);
        g.Enable(gles::SCISSOR_TEST);
        g.Scissor(0, (H / 2) as i32, (W / 2) as i32, (H / 2) as i32);
        g.ClearColor(0.0, 1.0, 0.0, 1.0);
        g.Clear(gles::COLOR_BUFFER_BIT);
        g.Disable(gles::SCISSOR_TEST);
    }
    let sync = create_fence_and_flush(loaded_egl, loaded_gles, env.dpy);
    let mut gl_errors = loaded_gles.drain_errors();

    // 3. Unrelated Group B waits on fence, samples `img`, and verifies exact Red/Blue/Green/White.
    // SAFETY: binds Group B context.
    if unsafe { e.MakeCurrent(env.dpy, surf_b, surf_b, ctx_b) } == egl::FALSE {
        return Err("gbm test eglMakeCurrent(ctx_b) failed".to_string());
    }
    wait_and_destroy_fence(loaded_egl, env.dpy, sync)?;
    let (fbo_b, tex_b_dst) = create_rgba_fbo(loaded_gles, W as i32, H as i32)?;
    let prog_b = compile_program(loaded_gles, GBM_TEX_VS, GBM_TEX_FS)?;
    let mut tex_b_src = 0u32;
    // SAFETY: allocates sampling texture in Group B.
    unsafe { g.GenTextures(1, &raw mut tex_b_src) };
    sample_image_to_fbo(g, fbo_b, prog_b, tex_b_src, img, W as i32, H as i32);

    let mut sampled = vec![0u8; (W * H * 4) as usize];
    // SAFETY: reads back sampled pixels in Group B.
    unsafe {
        g.ReadPixels(
            0,
            0,
            W as i32,
            H as i32,
            gles::RGBA,
            gles::UNSIGNED_BYTE,
            sampled.as_mut_ptr().cast(),
        );
    }
    gl_errors += loaded_gles.drain_errors();

    let sample_check = verify_gbm_sampled_quadrants(&sampled, W as usize);

    // 4. CPU readback via `gbm_bo_map(READ)` verifies BGRA [B,G,R] byte order.
    let (cpu_bytes, cpu_check) = read_and_verify_gbm_cpu(gbm_lib, bo, W, H);

    // SAFETY: tears down all GLES, EGL, and GBM resources.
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
        let _ = e.DestroyImageKHR(env.dpy, img);
        gbm_lib.gbm_bo_destroy(bo);
    }

    sample_check?;
    cpu_check?;
    Ok((fnv1a64(&cpu_bytes), gl_errors))
}

fn verify_gbm_sampled_quadrants(sampled: &[u8], w: usize) -> Result<(), String> {
    let at = |x: usize, y: usize| -> [u8; 4] {
        let off = (y * w + x) * 4;
        [
            sampled[off],
            sampled[off + 1],
            sampled[off + 2],
            sampled[off + 3],
        ]
    };
    for (label, got, want) in [
        ("Red(CPU->GPU)", at(32, 32), [255, 0, 0]),
        ("Blue(CPU->GPU)", at(96, 32), [0, 0, 255]),
        ("Green(GroupA->GroupB)", at(32, 96), [0, 255, 0]),
        ("White", at(96, 96), [255, 255, 255]),
    ] {
        if got[0].abs_diff(want[0]) > 2
            || got[1].abs_diff(want[1]) > 2
            || got[2].abs_diff(want[2]) > 2
        {
            return Err(format!(
                "GBM XRGB8888 GPU sample {label}: got={got:?} want={want:?}"
            ));
        }
    }
    Ok(())
}

fn read_and_verify_gbm_cpu(
    gbm_lib: &gbm::GbmLib,
    bo: *mut gbm::gbm_bo,
    w: u32,
    h: u32,
) -> (Vec<u8>, Result<(), String>) {
    let mut read_stride = 0u32;
    let mut read_map = ptr::null_mut();
    let mut cpu_bytes = vec![0u8; (w * h * 3) as usize];
    // SAFETY: maps BO for CPU readback (`TRANSFER_FROM_HOST`).
    let rptr = unsafe {
        gbm_lib.gbm_bo_map(
            bo,
            0,
            0,
            w,
            h,
            gbm::gbm_bo_transfer_flags_GBM_BO_TRANSFER_READ,
            &raw mut read_stride,
            &raw mut read_map,
        )
    };
    if rptr.is_null() {
        return (cpu_bytes, Err("gbm_bo_map(READ) failed".to_string()));
    }
    if read_stride < w * 4 {
        // SAFETY: unmaps BO when driver reports undersized pitch.
        unsafe { gbm_lib.gbm_bo_unmap(bo, read_map) };
        return (
            cpu_bytes,
            Err(format!("gbm_bo_map(READ) stride {read_stride} < {}", w * 4)),
        );
    }
    for y in 0..h {
        for x in 0..w {
            let src_off = (y as usize) * (read_stride as usize) + (x as usize) * 4;
            let dst_off = ((y * w + x) as usize) * 3;
            // SAFETY: `src_off + 3 <= read_stride * h`.
            let px = unsafe {
                [
                    *rptr.cast::<u8>().add(src_off),
                    *rptr.cast::<u8>().add(src_off + 1),
                    *rptr.cast::<u8>().add(src_off + 2),
                ]
            };
            cpu_bytes[dst_off..dst_off + 3].copy_from_slice(&px);
        }
    }
    // SAFETY: unmaps CPU readback region.
    unsafe { gbm_lib.gbm_bo_unmap(bo, read_map) };
    let rgb_at = |x: usize, y: usize| -> [u8; 3] {
        let off = (y * (w as usize) + x) * 3;
        [cpu_bytes[off], cpu_bytes[off + 1], cpu_bytes[off + 2]]
    };
    for (label, got, want) in [
        ("CPU-read Red [B,G,R]", rgb_at(32, 32), [0, 0, 255]),
        ("CPU-read Blue [B,G,R]", rgb_at(96, 32), [255, 0, 0]),
        ("CPU-read Green [B,G,R]", rgb_at(32, 96), [0, 255, 0]),
        ("CPU-read White [B,G,R]", rgb_at(96, 96), [255, 255, 255]),
    ] {
        if got[0].abs_diff(want[0]) > 2
            || got[1].abs_diff(want[1]) > 2
            || got[2].abs_diff(want[2]) > 2
        {
            return (
                cpu_bytes,
                Err(format!("GBM XRGB8888 {label}: got={got:?} want={want:?}")),
            );
        }
    }
    (cpu_bytes, Ok(()))
}

const MG_VS: &str = concat!(
    "#version 150\n",
    "const vec2 POS[4] = vec2[4](vec2(-1.0,-1.0), vec2(1.0,-1.0), vec2(-1.0,1.0), vec2(1.0,1.0));\n",
    "void main() { gl_Position = vec4(POS[gl_VertexID], 0.0, 1.0); }\n",
);

const MG_FS: &str = concat!(
    "#version 150\n",
    "layout(std140) uniform buf {\n",
    "    vec4 color;\n",
    "} _14;\n",
    "layout(std140) uniform extra {\n",
    "    vec4 bias;\n",
    "} _23;\n",
    "out vec4 fragColor;\n",
    "void main() { fragColor = clamp(_14.color + _23.bias, 0.0, 1.0); }\n",
);

struct DesktopGlGuard<'a> {
    e: &'a egl::Egl,
    dpy: egl::types::EGLDisplay,
    surf: egl::types::EGLSurface,
    ctx: egl::types::EGLContext,
    restore_gles_api: bool,
}

impl Drop for DesktopGlGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: tears down any live Desktop GL handles and restores EGL_OPENGL_ES_API on this thread.
        unsafe {
            if !self.ctx.is_null() {
                let _ = self
                    .e
                    .MakeCurrent(self.dpy, ptr::null(), ptr::null(), ptr::null());
                let _ = self.e.DestroyContext(self.dpy, self.ctx);
            }
            if !self.surf.is_null() {
                let _ = self.e.DestroySurface(self.dpy, self.surf);
            }
            if self.restore_gles_api {
                let _ = self.e.BindAPI(egl::OPENGL_ES_API);
            }
        }
    }
}

pub fn run_desktop_gl_mobileglues(loaded_egl: &LoadedEgl, frames: u32) -> BenchRecord {
    let case = "desktop_gl_mobileglues";
    let e = &loaded_egl.api;
    // SAFETY: acquires and initializes default EGL display.
    let dpy = unsafe { e.GetDisplay(ptr::null_mut()) };
    if dpy.is_null() {
        return BenchRecord::failure(case, "eglGetDisplay returned NO_DISPLAY");
    }
    let (mut maj, mut min) = (0, 0);
    // SAFETY: initializes EGL display and binds Desktop OpenGL API (MobileGlues lazy activation).
    if unsafe { e.Initialize(dpy, &raw mut maj, &raw mut min) } == egl::FALSE {
        return BenchRecord::failure(case, "eglInitialize failed");
    }
    // SAFETY: explicitly requests EGL_OPENGL_API to trigger MobileGlues activation.
    if unsafe { e.BindAPI(egl::OPENGL_API) } == egl::FALSE {
        return BenchRecord::failure(case, "eglBindAPI(EGL_OPENGL_API) failed");
    }
    let mut guard = DesktopGlGuard {
        e,
        dpy,
        surf: ptr::null(),
        ctx: ptr::null(),
        restore_gles_api: true,
    };
    let cfg_attribs = [
        egl::SURFACE_TYPE as egl::types::EGLint,
        egl::PBUFFER_BIT as egl::types::EGLint,
        egl::RENDERABLE_TYPE as egl::types::EGLint,
        egl::OPENGL_BIT as egl::types::EGLint,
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
    // SAFETY: chooses an EGL_OPENGL_BIT config.
    if unsafe { e.ChooseConfig(dpy, cfg_attribs.as_ptr(), &raw mut cfg, 1, &raw mut num) }
        == egl::FALSE
        || num == 0
        || cfg.is_null()
    {
        return BenchRecord::failure(case, "eglChooseConfig(EGL_OPENGL_BIT) returned no config");
    }
    let pbuf_attribs = [
        egl::WIDTH as egl::types::EGLint,
        128,
        egl::HEIGHT as egl::types::EGLint,
        128,
        egl::NONE as egl::types::EGLint,
    ];
    // SAFETY: creates 128x128 Desktop GL pbuffer.
    guard.surf = unsafe { e.CreatePbufferSurface(dpy, cfg, pbuf_attribs.as_ptr()) };
    if guard.surf.is_null() {
        return BenchRecord::failure(case, "eglCreatePbufferSurface failed");
    }
    let ctx_attribs = [
        egl::CONTEXT_MAJOR_VERSION as egl::types::EGLint,
        3,
        egl::CONTEXT_MINOR_VERSION as egl::types::EGLint,
        3,
        egl::NONE as egl::types::EGLint,
    ];
    // SAFETY: creates Desktop GL 3.3 context (fallback to default Desktop GL).
    let mut ctx = unsafe { e.CreateContext(dpy, cfg, ptr::null(), ctx_attribs.as_ptr()) };
    if ctx.is_null() {
        let fallback = [egl::NONE as egl::types::EGLint];
        // SAFETY: fallback Desktop GL context creation.
        ctx = unsafe { e.CreateContext(dpy, cfg, ptr::null(), fallback.as_ptr()) };
    }
    if ctx.is_null() {
        // SAFETY: reads EGL error; `guard` destroys `surf` and restores GLES API on drop.
        let err = unsafe { e.GetError() };
        return BenchRecord::failure(
            case,
            format!("eglCreateContext(EGL_OPENGL_API) failed 0x{err:x}"),
        );
    }
    guard.ctx = ctx;
    // SAFETY: binds Desktop GL context before resolving Desktop GL symbols.
    if unsafe { e.MakeCurrent(dpy, guard.surf, guard.surf, guard.ctx) } == egl::FALSE {
        return BenchRecord::failure(case, "eglMakeCurrent(Desktop GL) failed");
    }

    let loaded_gl = match LoadedDesktopGl::load(loaded_egl) {
        Ok(g) => g,
        Err(err) => return BenchRecord::failure(case, err),
    };
    let dgl = &loaded_gl.api;
    let _ = loaded_gl.drain_errors();

    let prog = match compile_desktop_program(dgl, MG_VS, MG_FS) {
        Ok(p) => p,
        Err(err) => return BenchRecord::failure(case, err),
    };

    let (mut vao, mut ubo0, mut ubo1) = (0u32, 0u32, 0u32);
    let color_data: [f32; 4] = [0.75, 0.25, 0.10, 1.0];
    let bias_data: [f32; 4] = [0.05, 0.25, 0.40, 0.0];
    let mut samples_ns = Vec::with_capacity(frames as usize);
    let t_all = Instant::now();

    // SAFETY: sets up VAO, `_14`/`_23` UBO bindings, `glDrawBuffers(GL_BACK_LEFT)`, and `glDepthRange`.
    unsafe {
        dgl.GenVertexArrays(1, &raw mut vao);
        dgl.BindVertexArray(vao);
        dgl.GenBuffers(1, &raw mut ubo0);
        dgl.BindBuffer(gl::UNIFORM_BUFFER, ubo0);
        dgl.BufferData(
            gl::UNIFORM_BUFFER,
            std::mem::size_of_val(&color_data) as isize,
            color_data.as_ptr().cast(),
            gl::STATIC_DRAW,
        );
        dgl.GenBuffers(1, &raw mut ubo1);
        dgl.BindBuffer(gl::UNIFORM_BUFFER, ubo1);
        dgl.BufferData(
            gl::UNIFORM_BUFFER,
            std::mem::size_of_val(&bias_data) as isize,
            bias_data.as_ptr().cast(),
            gl::STATIC_DRAW,
        );
        dgl.UseProgram(prog);
        let idx0 = dgl.GetUniformBlockIndex(prog, c"buf".as_ptr());
        let idx1 = dgl.GetUniformBlockIndex(prog, c"extra".as_ptr());
        if idx0 != gl::INVALID_INDEX {
            dgl.UniformBlockBinding(prog, idx0, 0);
        }
        if idx1 != gl::INVALID_INDEX {
            dgl.UniformBlockBinding(prog, idx1, 1);
        }
        dgl.BindBufferBase(gl::UNIFORM_BUFFER, 0, ubo0);
        dgl.BindBufferBase(gl::UNIFORM_BUFFER, 1, ubo1);
        dgl.Viewport(0, 0, 128, 128);
        dgl.DepthRange(0.0, 1.0);
        let draw_buf = gl::BACK_LEFT;
        dgl.DrawBuffers(1, &raw const draw_buf);
    }

    for _ in 0..frames {
        let t0 = Instant::now();
        // SAFETY: draws fullscreen quad via Desktop GL 3.3 / MobileGlues.
        unsafe {
            dgl.ClearColor(0.0, 0.0, 0.0, 1.0);
            dgl.Clear(gl::COLOR_BUFFER_BIT);
            dgl.DrawArrays(gl::TRIANGLE_STRIP, 0, 4);
            dgl.Finish();
        }
        samples_ns.push(t0.elapsed().as_nanos() as u64);
    }
    let total_ns = t_all.elapsed().as_nanos() as u64;
    let mut pixels = vec![0u8; 128 * 128 * 4];
    // SAFETY: reads back rendered Desktop GL framebuffer.
    unsafe {
        dgl.ReadPixels(
            0,
            0,
            128,
            128,
            gl::RGBA,
            gl::UNSIGNED_BYTE,
            pixels.as_mut_ptr().cast(),
        );
    }
    let gl_errors = loaded_gl.drain_errors();

    let center = &pixels[(64 * 128 + 64) * 4..(64 * 128 + 64) * 4 + 4];
    let color_err = if center[0].abs_diff(204) > 3
        || center[1].abs_diff(128) > 3
        || center[2].abs_diff(128) > 3
    {
        Some(format!(
            "desktop_gl color mismatch: got={center:?} want~[204,128,128,255]"
        ))
    } else {
        None
    };

    // SAFETY: releases Desktop GL objects while context is current; `guard` drops EGL handles and restores GLES API.
    unsafe {
        dgl.DeleteBuffers(1, &raw const ubo0);
        dgl.DeleteBuffers(1, &raw const ubo1);
        dgl.DeleteVertexArrays(1, &raw const vao);
        dgl.DeleteProgram(prog);
    }
    drop(guard);

    BenchRecord {
        case: case.to_string(),
        ok: gl_errors == 0 && color_err.is_none(),
        checksum: fnv1a64(&pixels),
        timing: TimingStats::from_samples_ns(&samples_ns, total_ns),
        gl_errors,
        live_contexts: None,
        target_contexts: None,
        gbm_checksum: None,
        error: color_err,
    }
}

fn compile_desktop_program(
    dgl: &gl::Gl,
    vs_src: &str,
    fs_src: &str,
) -> Result<gl::types::GLuint, String> {
    let compile = |kind: gl::types::GLenum, src: &str| -> Result<gl::types::GLuint, String> {
        let c_src = CString::new(src).map_err(|e| e.to_string())?;
        let p = c_src.as_ptr();
        // SAFETY: Desktop GL context is current and `p` is NUL-terminated.
        let s = unsafe {
            let shader = dgl.CreateShader(kind);
            dgl.ShaderSource(shader, 1, &raw const p, ptr::null());
            dgl.CompileShader(shader);
            shader
        };
        let mut ok: gl::types::GLint = 0;
        // SAFETY: queries compile status of `s`.
        unsafe { dgl.GetShaderiv(s, gl::COMPILE_STATUS, &raw mut ok) };
        if ok == 0 {
            // SAFETY: deletes failed shader handle.
            unsafe { dgl.DeleteShader(s) };
            return Err(format!("desktop GL shader 0x{kind:x} compile failed"));
        }
        Ok(s)
    };
    let vs = compile(gl::VERTEX_SHADER, vs_src)?;
    let fs = match compile(gl::FRAGMENT_SHADER, fs_src) {
        Ok(s) => s,
        Err(err) => {
            // SAFETY: deletes vertex shader on fragment compile failure.
            unsafe { dgl.DeleteShader(vs) };
            return Err(err);
        }
    };
    // SAFETY: links Desktop GL program and releases intermediate shaders.
    let prog = unsafe {
        let p = dgl.CreateProgram();
        dgl.AttachShader(p, vs);
        dgl.AttachShader(p, fs);
        dgl.LinkProgram(p);
        dgl.DeleteShader(vs);
        dgl.DeleteShader(fs);
        p
    };
    let mut ok: gl::types::GLint = 0;
    // SAFETY: queries link status of `prog`.
    unsafe { dgl.GetProgramiv(prog, gl::LINK_STATUS, &raw mut ok) };
    if ok == 0 {
        // SAFETY: deletes failed program handle.
        unsafe { dgl.DeleteProgram(prog) };
        return Err("desktop GL glLinkProgram failed".to_string());
    }
    Ok(prog)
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

fn run_kms_scanout_inner(
    loaded_egl: &LoadedEgl,
    loaded_gles: &LoadedGles,
    case: &str,
    fourcc: u32,
    frames: u32,
) -> Result<BenchRecord, String> {
    let e = &loaded_egl.api;
    let g = &loaded_gles.api;
    let gbm_lib = load_gbm()?;
    let kms = KmsDisplay::open_card0()?;
    let w = u32::from(kms.mode.hdisplay);
    let h = u32::from(kms.mode.vdisplay);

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

    let dpy = get_gbm_egl_display(e, gbm_dev)?;
    let (cfg, es3) = choose_window_config(e, dpy)?;
    let egl_surf = create_gbm_egl_surface(e, dpy, cfg, gbm_surf)?;
    let ctx_attribs = [
        egl::CONTEXT_CLIENT_VERSION as egl::types::EGLint,
        if es3 { 3 } else { 2 },
        egl::NONE as egl::types::EGLint,
    ];
    // SAFETY: creates GLES context for KMS scanout rendering.
    let ctx = unsafe { e.CreateContext(dpy, cfg, ptr::null(), ctx_attribs.as_ptr()) };
    if ctx.is_null() {
        return Err("eglCreateContext(GBM) failed".to_string());
    }
    // SAFETY: binds GBM window surface context.
    if unsafe { e.MakeCurrent(dpy, egl_surf, egl_surf, ctx) } == egl::FALSE {
        return Err("eglMakeCurrent(GBM) failed".to_string());
    }

    let mut fb_cache: HashMap<usize, u32> = HashMap::new();
    let mut prev_bo: *mut gbm::gbm_bo = ptr::null_mut();
    let mut samples_ns = Vec::with_capacity(frames as usize);
    let mut final_patch = vec![0u8; 64 * 64 * 4];
    let t_all = Instant::now();

    for f in 0..frames {
        let t0 = Instant::now();
        let phase = ((f * 3) & 0xff) as f32 / 255.0;
        // SAFETY: renders frame into GBM window surface and swaps buffers.
        unsafe {
            g.Viewport(0, 0, w as i32, h as i32);
            g.ClearColor(phase, 0.25, 1.0 - phase, 1.0);
            g.Clear(gles::COLOR_BUFFER_BIT);
            if f + 1 == frames {
                g.ReadPixels(
                    (w / 2).saturating_sub(32) as i32,
                    (h / 2).saturating_sub(32) as i32,
                    64,
                    64,
                    gles::RGBA,
                    gles::UNSIGNED_BYTE,
                    final_patch.as_mut_ptr().cast(),
                );
            }
            if e.SwapBuffers(dpy, egl_surf) == egl::FALSE {
                return Err(format!("eglSwapBuffers failed at frame {f}"));
            }
        }
        // SAFETY: locks freshly swapped front BO from `gbm_surface`.
        let bo = unsafe { gbm_lib.gbm_surface_lock_front_buffer(gbm_surf) };
        if bo.is_null() {
            return Err(format!(
                "gbm_surface_lock_front_buffer returned null at frame {f}"
            ));
        }
        let bo_key = bo as usize;
        let fb_id = if let Some(&id) = fb_cache.get(&bo_key) {
            id
        } else {
            // SAFETY: reads BO GEM handle and pitch for DRM_IOCTL_MODE_ADDFB2.
            let (handle, stride) = unsafe {
                (
                    gbm_lib.gbm_bo_get_handle(bo).u32_,
                    gbm_lib.gbm_bo_get_stride(bo),
                )
            };
            let id = kms.add_fb2(w, h, fourcc, handle, stride)?;
            fb_cache.insert(bo_key, id);
            id
        };

        if f == 0 {
            kms.set_crtc(fb_id)?;
        } else {
            kms.page_flip_and_wait(fb_id, u64::from(f), 3000)?;
        }
        if !prev_bo.is_null() {
            // SAFETY: releases previous front buffer now that flip completed.
            unsafe { gbm_lib.gbm_surface_release_buffer(gbm_surf, prev_bo) };
        }
        prev_bo = bo;
        if f == 5 {
            let _ = writeln!(std::io::stderr(), "KMS_ACTIVE {case}");
            let _ = std::io::stderr().flush();
        }
        samples_ns.push(t0.elapsed().as_nanos() as u64);
    }

    let total_ns = t_all.elapsed().as_nanos() as u64;
    let gl_errors = loaded_gles.drain_errors();

    if !prev_bo.is_null() {
        // SAFETY: releases final locked front buffer before tearing down surface.
        unsafe { gbm_lib.gbm_surface_release_buffer(gbm_surf, prev_bo) };
    }
    for (_, fb_id) in fb_cache {
        kms.rm_fb(fb_id);
    }
    // SAFETY: releases EGL + GBM resources in reverse creation order.
    unsafe {
        let _ = e.MakeCurrent(dpy, ptr::null(), ptr::null(), ptr::null());
        let _ = e.DestroySurface(dpy, egl_surf);
        let _ = e.DestroyContext(dpy, ctx);
        gbm_lib.gbm_surface_destroy(gbm_surf);
        gbm_lib.gbm_device_destroy(gbm_dev);
    }

    Ok(BenchRecord {
        case: case.to_string(),
        ok: gl_errors == 0,
        checksum: fnv1a64(&final_patch),
        timing: TimingStats::from_samples_ns(&samples_ns, total_ns),
        gl_errors,
        live_contexts: None,
        target_contexts: None,
        gbm_checksum: None,
        error: None,
    })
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

fn get_gbm_egl_display(
    e: &egl::Egl,
    gbm_dev: *mut gbm::gbm_device,
) -> Result<egl::types::EGLDisplay, String> {
    let dpy = if e.GetPlatformDisplayEXT.is_loaded() {
        // SAFETY: acquires EGLDisplay for `EGL_PLATFORM_GBM_KHR`.
        unsafe {
            e.GetPlatformDisplayEXT(egl::PLATFORM_GBM_KHR, gbm_dev.cast::<c_void>(), ptr::null())
        }
    } else {
        // SAFETY: fallback to legacy `eglGetDisplay(gbm_dev)`.
        unsafe { e.GetDisplay(gbm_dev.cast::<c_void>()) }
    };
    if dpy.is_null() {
        return Err("eglGetPlatformDisplayEXT(GBM) returned NO_DISPLAY".to_string());
    }
    let (mut maj, mut min) = (0, 0);
    // SAFETY: initializes GBM EGL display and selects OpenGL ES API.
    if unsafe { e.Initialize(dpy, &raw mut maj, &raw mut min) } == egl::FALSE {
        return Err("eglInitialize(GBM) failed".to_string());
    }
    // SAFETY: binds OpenGL ES API for GBM scanout.
    let _ = unsafe { e.BindAPI(egl::OPENGL_ES_API) };
    Ok(dpy)
}

fn choose_window_config(
    e: &egl::Egl,
    dpy: egl::types::EGLDisplay,
) -> Result<(egl::types::EGLConfig, bool), String> {
    for (bit, is_es3) in [
        (egl::OPENGL_ES3_BIT as egl::types::EGLint, true),
        (egl::OPENGL_ES2_BIT as egl::types::EGLint, false),
    ] {
        let attribs = [
            egl::SURFACE_TYPE as egl::types::EGLint,
            egl::WINDOW_BIT as egl::types::EGLint,
            egl::RENDERABLE_TYPE as egl::types::EGLint,
            bit,
            egl::RED_SIZE as egl::types::EGLint,
            8,
            egl::GREEN_SIZE as egl::types::EGLint,
            8,
            egl::BLUE_SIZE as egl::types::EGLint,
            8,
            egl::NONE as egl::types::EGLint,
        ];
        let mut cfg: egl::types::EGLConfig = ptr::null();
        let mut num = 0;
        // SAFETY: chooses an EGL window config for GBM surface.
        let ok = unsafe { e.ChooseConfig(dpy, attribs.as_ptr(), &raw mut cfg, 1, &raw mut num) };
        if ok != egl::FALSE && num > 0 && !cfg.is_null() {
            return Ok((cfg, is_es3));
        }
    }
    Err("eglChooseConfig(EGL_WINDOW_BIT) found no config".to_string())
}

fn create_gbm_egl_surface(
    e: &egl::Egl,
    dpy: egl::types::EGLDisplay,
    cfg: egl::types::EGLConfig,
    gbm_surf: *mut gbm::gbm_surface,
) -> Result<egl::types::EGLSurface, String> {
    let surf = if e.CreatePlatformWindowSurfaceEXT.is_loaded() {
        // SAFETY: creates platform GBM window surface.
        unsafe {
            e.CreatePlatformWindowSurfaceEXT(dpy, cfg, gbm_surf.cast::<c_void>(), ptr::null())
        }
    } else {
        // SAFETY: fallback to legacy `eglCreateWindowSurface`.
        unsafe { e.CreateWindowSurface(dpy, cfg, gbm_surf.cast::<c_void>(), ptr::null()) }
    };
    if surf.is_null() {
        // SAFETY: reads EGL error.
        let err = unsafe { e.GetError() };
        return Err(format!("eglCreateWindowSurface(GBM) failed: 0x{err:x}"));
    }
    Ok(surf)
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
