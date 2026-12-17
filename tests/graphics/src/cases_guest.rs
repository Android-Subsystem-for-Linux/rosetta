//! Linux guest-only headless Rosetta contract probes: GBM `XRGB8888` cross-group + CPU map,
//! and Desktop GL MobileGlues QtQuick `_14`/`_23` GLSL 150.

#![cfg(target_os = "linux")]

use crate::drm_kms::{gbm, load_gbm, sys as drm};
use crate::gl_helpers::{
    EglEnv, EglTarget, assert_pixel_near, compile_desktop_program, compile_quad_program,
    create_fence_and_flush, create_rgba_fbo, rgb_at, rgba_at, sample_image_to_fbo,
    wait_and_destroy_fence,
};
use crate::gl_sys::{LoadedDesktopGl, LoadedEgl, LoadedGles, egl, gl, gles};
use crate::stats::{BenchRecord, TimingStats, fnv1a64};
use std::ffi::CString;
use std::ptr;
use std::time::Instant;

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

fn with_mapped_bo<R>(
    gbm_lib: &gbm::GbmLib,
    bo: *mut gbm::gbm_bo,
    (w, h): (u32, u32),
    flags: u32,
    label: &str,
    f: impl FnOnce(*mut u8, usize) -> R,
) -> Result<R, String> {
    let (mut stride, mut map_data) = (0u32, ptr::null_mut());
    // SAFETY: maps full `w x h` BO for CPU transfer `flags`.
    let mapped =
        unsafe { gbm_lib.gbm_bo_map(bo, 0, 0, w, h, flags, &raw mut stride, &raw mut map_data) };
    if mapped.is_null() {
        return Err(format!("gbm_bo_map({label}) failed"));
    }
    if stride < w * 4 {
        // SAFETY: unmaps BO when driver reports undersized pitch.
        unsafe { gbm_lib.gbm_bo_unmap(bo, map_data) };
        return Err(format!("gbm_bo_map({label}) stride {stride} < {}", w * 4));
    }
    let out = f(mapped.cast::<u8>(), stride as usize);
    // SAFETY: unmaps CPU transfer region and flushes host transfer.
    unsafe { gbm_lib.gbm_bo_unmap(bo, map_data) };
    Ok(out)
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
    // SAFETY: allocates linear 128x128 XRGB8888 BO for CPU write + GPU sample + CPU readback.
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
    let res = run_gbm_xrgb_with_bo(loaded_egl, loaded_gles, env, gbm_lib, bo, W, H);
    // SAFETY: destroys BO after all GLES/EGL handles referencing it are released.
    unsafe { gbm_lib.gbm_bo_destroy(bo) };
    res
}

fn write_gbm_xrgb_pattern(
    gbm_lib: &gbm::GbmLib,
    bo: *mut gbm::gbm_bo,
    w: u32,
    h: u32,
) -> Result<(), String> {
    with_mapped_bo(
        gbm_lib,
        bo,
        (w, h),
        gbm::gbm_bo_transfer_flags_GBM_BO_TRANSFER_WRITE,
        "WRITE",
        |ptr, stride| {
            for y in 0..h {
                for x in 0..w {
                    let bgra: [u8; 4] = if y < h / 2 {
                        if x < w / 2 {
                            [0, 0, 255, 255] // Red in XRGB8888 [B,G,R,X]
                        } else {
                            [255, 0, 0, 255] // Blue in XRGB8888 [B,G,R,X]
                        }
                    } else {
                        [255, 255, 255, 255]
                    };
                    let off = (y as usize) * stride + (x as usize) * 4;
                    // SAFETY: `(x, y)` lies strictly inside `w x h` with pitch `stride`.
                    unsafe { ptr::copy_nonoverlapping(bgra.as_ptr(), ptr.add(off), 4) };
                }
            }
        },
    )
}

fn import_gbm_dmabuf_image(
    e: &egl::Egl,
    dpy: egl::types::EGLDisplay,
    gbm_lib: &gbm::GbmLib,
    bo: *mut gbm::gbm_bo,
    w: u32,
    h: u32,
) -> Result<egl::types::EGLImageKHR, String> {
    // SAFETY: exports PRIME dma-buf FD and stride for EGL_LINUX_DMA_BUF_EXT import.
    let (dmabuf_fd, bo_stride) =
        unsafe { (gbm_lib.gbm_bo_get_fd(bo), gbm_lib.gbm_bo_get_stride(bo)) };
    if dmabuf_fd < 0 {
        return Err("gbm_bo_get_fd failed".to_string());
    }
    let attribs = [
        egl::WIDTH as egl::types::EGLint,
        w as i32,
        egl::HEIGHT as egl::types::EGLint,
        h as i32,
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
    // SAFETY: imports dma-buf as EGLImageKHR on `dpy`, then closes caller FD.
    let img = unsafe {
        let image = e.CreateImageKHR(
            dpy,
            ptr::null(),
            egl::LINUX_DMA_BUF_EXT,
            ptr::null(),
            attribs.as_ptr(),
        );
        libc::close(dmabuf_fd);
        image
    };
    if img.is_null() {
        // SAFETY: reads EGL error.
        let err = unsafe { e.GetError() };
        return Err(format!(
            "eglCreateImageKHR(LINUX_DMA_BUF XRGB8888) failed: 0x{err:x}"
        ));
    }
    Ok(img)
}

fn paint_gbm_green_quadrant(
    g: &gles::Gles2,
    img: egl::types::EGLImageKHR,
    w: i32,
    h: i32,
) -> (u32, u32) {
    let (mut tex, mut fbo) = (0u32, 0u32);
    // SAFETY: binds dma-buf EGLImage as FBO attachment in Group A and draws Green quadrant.
    unsafe {
        g.GenTextures(1, &raw mut tex);
        g.BindTexture(gles::TEXTURE_2D, tex);
        g.EGLImageTargetTexture2DOES(gles::TEXTURE_2D, img);
        g.GenFramebuffers(1, &raw mut fbo);
        g.BindFramebuffer(gles::FRAMEBUFFER, fbo);
        g.FramebufferTexture2D(
            gles::FRAMEBUFFER,
            gles::COLOR_ATTACHMENT0,
            gles::TEXTURE_2D,
            tex,
            0,
        );
        g.Viewport(0, 0, w, h);
        g.Enable(gles::SCISSOR_TEST);
        g.Scissor(0, h / 2, w / 2, h / 2);
        g.ClearColor(0.0, 1.0, 0.0, 1.0);
        g.Clear(gles::COLOR_BUFFER_BIT);
        g.Disable(gles::SCISSOR_TEST);
    }
    (tex, fbo)
}

fn run_gbm_xrgb_with_bo(
    loaded_egl: &LoadedEgl,
    loaded_gles: &LoadedGles,
    env: &EglEnv,
    gbm_lib: &gbm::GbmLib,
    bo: *mut gbm::gbm_bo,
    w: u32,
    h: u32,
) -> Result<(u64, u32), String> {
    let e = &loaded_egl.api;
    let g = &loaded_gles.api;
    write_gbm_xrgb_pattern(gbm_lib, bo, w, h)?;
    let img = import_gbm_dmabuf_image(e, env.dpy, gbm_lib, bo, w, h)?;

    let (surf_a, ctx_a) = env.create_pbuffer_context(loaded_egl, 128, 128)?;
    let (surf_b, ctx_b) = env.create_pbuffer_context(loaded_egl, 128, 128)?;

    env.make_current(loaded_egl, surf_a, ctx_a, "gbm test eglMakeCurrent(ctx_a)")?;
    let (tex_a, fbo_a) = paint_gbm_green_quadrant(g, img, w as i32, h as i32);
    let sync = create_fence_and_flush(loaded_egl, loaded_gles, env.dpy);
    let mut gl_errors = loaded_gles.drain_errors();

    env.make_current(loaded_egl, surf_b, ctx_b, "gbm test eglMakeCurrent(ctx_b)")?;
    wait_and_destroy_fence(loaded_egl, env.dpy, sync)?;
    let (fbo_b, tex_b_dst) = create_rgba_fbo(loaded_gles, w as i32, h as i32)?;
    let prog_b = compile_quad_program(loaded_gles)?;
    let mut tex_b_src = 0u32;
    // SAFETY: allocates sampling texture in Group B.
    unsafe { g.GenTextures(1, &raw mut tex_b_src) };
    let mut sampled = vec![0u8; (w * h * 4) as usize];
    sample_image_to_fbo(
        g,
        fbo_b,
        prog_b,
        tex_b_src,
        img,
        (w as i32, h as i32),
        &mut sampled,
    );
    gl_errors += loaded_gles.drain_errors();

    let sample_check = verify_gbm_sampled_quadrants(&sampled, w as usize);
    let cpu_res = read_and_verify_gbm_cpu(gbm_lib, bo, w, h);

    // SAFETY: releases GLES objects in their owning contexts before returning check results.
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
    // SAFETY: destroys imported EGLImage after consumer contexts are torn down.
    unsafe {
        let _ = e.DestroyImageKHR(env.dpy, img);
    }

    sample_check?;
    let cpu_bytes = cpu_res?;
    Ok((fnv1a64(&cpu_bytes), gl_errors))
}

fn verify_gbm_sampled_quadrants(sampled: &[u8], w: usize) -> Result<(), String> {
    for (label, x, y, want) in [
        ("Red(CPU->GPU)", 32, 32, [255, 0, 0]),
        ("Blue(CPU->GPU)", 96, 32, [0, 0, 255]),
        ("Green(GroupA->GroupB)", 32, 96, [0, 255, 0]),
        ("White", 96, 96, [255, 255, 255]),
    ] {
        assert_pixel_near(
            &rgba_at(sampled, w, x, y),
            &want,
            2,
            &format!("GBM XRGB8888 GPU sample {label}"),
        )?;
    }
    Ok(())
}

fn read_and_verify_gbm_cpu(
    gbm_lib: &gbm::GbmLib,
    bo: *mut gbm::gbm_bo,
    w: u32,
    h: u32,
) -> Result<Vec<u8>, String> {
    let cpu_bytes = with_mapped_bo(
        gbm_lib,
        bo,
        (w, h),
        gbm::gbm_bo_transfer_flags_GBM_BO_TRANSFER_READ,
        "READ",
        |rptr, read_stride| {
            let mut out = vec![0u8; (w * h * 3) as usize];
            for y in 0..h {
                for x in 0..w {
                    let src = (y as usize) * read_stride + (x as usize) * 4;
                    let dst = ((y * w + x) as usize) * 3;
                    // SAFETY: `src + 3 <= read_stride * h`.
                    unsafe {
                        out[dst] = *rptr.add(src);
                        out[dst + 1] = *rptr.add(src + 1);
                        out[dst + 2] = *rptr.add(src + 2);
                    }
                }
            }
            out
        },
    )?;
    for (label, x, y, want) in [
        ("CPU-read Red [B,G,R]", 32, 32, [0, 0, 255]),
        ("CPU-read Blue [B,G,R]", 96, 32, [255, 0, 0]),
        ("CPU-read Green [B,G,R]", 32, 96, [0, 255, 0]),
        ("CPU-read White [B,G,R]", 96, 96, [255, 255, 255]),
    ] {
        assert_pixel_near(
            &rgb_at(&cpu_bytes, w as usize, x, y),
            &want,
            2,
            &format!("GBM XRGB8888 {label}"),
        )?;
    }
    Ok(cpu_bytes)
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
}

impl Drop for DesktopGlGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: tears down Desktop GL handles and restores `EGL_OPENGL_ES_API` on this thread.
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
            let _ = self.e.BindAPI(egl::OPENGL_ES_API);
        }
    }
}

fn setup_desktop_gl_pipeline(dgl: &gl::Gl, prog: gl::types::GLuint) -> (u32, u32, u32) {
    let (mut vao, mut ubo0, mut ubo1) = (0u32, 0u32, 0u32);
    let color_data: [f32; 4] = [0.75, 0.25, 0.10, 1.0];
    let bias_data: [f32; 4] = [0.05, 0.25, 0.40, 0.0];
    // SAFETY: sets up VAO, `_14`/`_23` UBO bindings, `glDrawBuffers(GL_BACK_LEFT)`, and `glDepthRange`.
    unsafe {
        dgl.GenVertexArrays(1, &raw mut vao);
        dgl.BindVertexArray(vao);
        for (ubo, data) in [(&raw mut ubo0, &color_data), (&raw mut ubo1, &bias_data)] {
            dgl.GenBuffers(1, ubo);
            dgl.BindBuffer(gl::UNIFORM_BUFFER, *ubo);
            dgl.BufferData(
                gl::UNIFORM_BUFFER,
                std::mem::size_of_val(data) as isize,
                data.as_ptr().cast(),
                gl::STATIC_DRAW,
            );
        }
        dgl.UseProgram(prog);
        for (binding, name, ubo) in [(0, c"buf", ubo0), (1, c"extra", ubo1)] {
            let idx = dgl.GetUniformBlockIndex(prog, name.as_ptr());
            if idx != gl::INVALID_INDEX {
                dgl.UniformBlockBinding(prog, idx, binding);
            }
            dgl.BindBufferBase(gl::UNIFORM_BUFFER, binding, ubo);
        }
        dgl.Viewport(0, 0, 128, 128);
        dgl.DepthRange(0.0, 1.0);
        let draw_buf = gl::BACK_LEFT;
        dgl.DrawBuffers(1, &raw const draw_buf);
    }
    (vao, ubo0, ubo1)
}

fn render_desktop_gl_frames(
    loaded_gl: &LoadedDesktopGl,
    prog: gl::types::GLuint,
    frames: u32,
) -> (Vec<u8>, Vec<u64>, u64, u32) {
    let dgl = &loaded_gl.api;
    let (vao, ubo0, ubo1) = setup_desktop_gl_pipeline(dgl, prog);
    let mut samples_ns = Vec::with_capacity(frames as usize);
    let t_all = Instant::now();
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
    // SAFETY: deletes Desktop GL objects while context is current.
    unsafe {
        dgl.DeleteBuffers(1, &raw const ubo0);
        dgl.DeleteBuffers(1, &raw const ubo1);
        dgl.DeleteVertexArrays(1, &raw const vao);
        dgl.DeleteProgram(prog);
    }
    (pixels, samples_ns, total_ns, gl_errors)
}

fn create_desktop_context(e: &egl::Egl, env: &EglEnv) -> Result<egl::types::EGLContext, String> {
    let gl33 = [
        egl::CONTEXT_MAJOR_VERSION as egl::types::EGLint,
        3,
        egl::CONTEXT_MINOR_VERSION as egl::types::EGLint,
        3,
        egl::NONE as egl::types::EGLint,
    ];
    let fallback = [egl::NONE as egl::types::EGLint];
    for attribs in [&gl33[..], &fallback[..]] {
        // SAFETY: creates Desktop GL 3.3 context, falling back to default Desktop GL.
        let ctx = unsafe { e.CreateContext(env.dpy, env.cfg, ptr::null(), attribs.as_ptr()) };
        if !ctx.is_null() {
            return Ok(ctx);
        }
    }
    // SAFETY: queries last EGL error.
    let err = unsafe { e.GetError() };
    Err(format!("eglCreateContext(EGL_OPENGL_API) failed 0x{err:x}"))
}

pub fn run_desktop_gl_mobileglues(loaded_egl: &LoadedEgl, frames: u32) -> BenchRecord {
    let case = "desktop_gl_mobileglues";
    let env = match EglEnv::init(loaded_egl, EglTarget::DefaultDesktopGl) {
        Ok(env) => env,
        Err(err) => return BenchRecord::failure(case, err),
    };
    let mut guard = DesktopGlGuard {
        e: &loaded_egl.api,
        dpy: env.dpy,
        surf: ptr::null(),
        ctx: ptr::null(),
    };
    guard.surf = match env.create_pbuffer(loaded_egl, 128, 128) {
        Ok(s) => s,
        Err(err) => return BenchRecord::failure(case, err),
    };
    guard.ctx = match create_desktop_context(&loaded_egl.api, &env) {
        Ok(c) => c,
        Err(err) => return BenchRecord::failure(case, err),
    };
    if let Err(err) = env.make_current(
        loaded_egl,
        guard.surf,
        guard.ctx,
        "eglMakeCurrent(Desktop GL)",
    ) {
        return BenchRecord::failure(case, err);
    }
    let loaded_gl = match LoadedDesktopGl::load(loaded_egl) {
        Ok(g) => g,
        Err(err) => return BenchRecord::failure(case, err),
    };
    let _ = loaded_gl.drain_errors();
    let prog = match compile_desktop_program(&loaded_gl.api, MG_VS, MG_FS) {
        Ok(p) => p,
        Err(err) => return BenchRecord::failure(case, err),
    };
    let (pixels, samples_ns, total_ns, gl_errors) =
        render_desktop_gl_frames(&loaded_gl, prog, frames);
    drop(guard);

    let color_err = assert_pixel_near(
        &rgba_at(&pixels, 128, 64, 64),
        &[204, 128, 128],
        3,
        "desktop_gl color mismatch",
    )
    .err();
    BenchRecord::completed(
        case,
        fnv1a64(&pixels),
        TimingStats::from_samples_ns(&samples_ns, total_ns),
        gl_errors,
        color_err,
    )
}
