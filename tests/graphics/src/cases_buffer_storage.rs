//! Cross-process zero-copy `GL_EXT_buffer_storage` / MobileGlues `GL_ARB_buffer_storage`
//! and `EGL_KHR_create_context_no_error` (`GL_KHR_no_error`) contract verification.

#![cfg(target_os = "linux")]

use crate::gl_sys::{LoadedDesktopGl, LoadedEgl, LoadedGles, egl, gl, gles};
use crate::stats::{BenchRecord, FNV1A_INIT, TimingStats, fnv1a64_extend};
use std::ffi::{CStr, CString, c_char, c_void};
use std::io::Write;
use std::ptr;
use std::sync::atomic::{Ordering, fence};
use std::time::Instant;

const EGL_CONTEXT_OPENGL_NO_ERROR_KHR: egl::types::EGLint = 0x31B3;
const EGL_CONTEXT_OPENGL_DEBUG_ATTR: egl::types::EGLint = 0x31B0;
const GL_CONTEXT_FLAG_NO_ERROR_BIT: i32 = 0x0000_0008;

const GLES_VS: &str = concat!(
    "#version 300 es\n",
    "layout(location = 0) in vec2 aPos;\n",
    "layout(location = 1) in vec4 aColor;\n",
    "out vec4 vColor;\n",
    "void main() { vColor = aColor; gl_Position = vec4(aPos, 0.0, 1.0); }\n",
);

const GLES_FS: &str = concat!(
    "#version 300 es\n",
    "precision mediump float;\n",
    "in vec4 vColor;\n",
    "out vec4 fragColor;\n",
    "void main() { fragColor = vColor; }\n",
);

const GLES_CS: &str = concat!(
    "#version 310 es\n",
    "layout(local_size_x = 1, local_size_y = 1, local_size_z = 1) in;\n",
    "layout(std430, binding = 0) coherent buffer ProbeBuf { uint words[]; };\n",
    "void main() { words[256] = 0xA55A1337u; words[257] = 0xCAFEBABEu; }\n",
);

const DESKTOP_VS: &str = concat!(
    "#version 330 core\n",
    "layout(location = 0) in vec2 aPos;\n",
    "layout(location = 1) in vec4 aColor;\n",
    "out vec4 vColor;\n",
    "void main() { vColor = aColor; gl_Position = vec4(aPos, 0.0, 1.0); }\n",
);

const DESKTOP_FS: &str = concat!(
    "#version 330 core\n",
    "in vec4 vColor;\n",
    "out vec4 fragColor;\n",
    "void main() { fragColor = vColor; }\n",
);

#[repr(C)]
#[derive(Clone, Copy)]
struct Vertex {
    x: f32,
    y: f32,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
}

fn fullscreen_triangle(r: f32, g: f32, b: f32, a: f32) -> [Vertex; 3] {
    [
        Vertex {
            x: -1.0,
            y: -1.0,
            r,
            g,
            b,
            a,
        },
        Vertex {
            x: 3.0,
            y: -1.0,
            r,
            g,
            b,
            a,
        },
        Vertex {
            x: -1.0,
            y: 3.0,
            r,
            g,
            b,
            a,
        },
    ]
}

fn has_token(haystack: &str, token: &str) -> bool {
    haystack.split_ascii_whitespace().any(|t| t == token)
}

fn query_gles_extensions(g: &gles::Gles2) -> String {
    // SAFETY: caller holds a current GLES context.
    let ptr = unsafe { g.GetString(gles::EXTENSIONS) };
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: driver returned a NUL-terminated static extension string.
    unsafe { CStr::from_ptr(ptr.cast::<c_char>()) }
        .to_string_lossy()
        .into_owned()
}

fn query_desktop_extensions(dgl: &gl::Gl) -> String {
    let mut num = 0i32;
    // SAFETY: caller holds a current Desktop GL 3.3+ context.
    unsafe { dgl.GetIntegerv(gl::NUM_EXTENSIONS, &raw mut num) };
    let mut out = String::new();
    for i in 0..num.max(0) as u32 {
        // SAFETY: `i` is in `0..num` with a current Desktop GL context.
        let p = unsafe { dgl.GetStringi(gl::EXTENSIONS, i) };
        if !p.is_null() {
            if !out.is_empty() {
                out.push(' ');
            }
            // SAFETY: driver returned a NUL-terminated extension token.
            let s = unsafe { CStr::from_ptr(p.cast::<c_char>()) }.to_string_lossy();
            out.push_str(&s);
        }
    }
    out
}

fn compile_gles_program(
    g: &gles::Gles2,
    vs_src: &str,
    fs_src: &str,
) -> Result<gles::types::GLuint, String> {
    let vs = compile_gles_shader(g, gles::VERTEX_SHADER, vs_src)?;
    let fs = match compile_gles_shader(g, gles::FRAGMENT_SHADER, fs_src) {
        Ok(s) => s,
        Err(e) => {
            // SAFETY: cleans up vertex shader on fragment compile error.
            unsafe { g.DeleteShader(vs) };
            return Err(e);
        }
    };
    // SAFETY: links GLES program from compiled shaders and frees intermediates.
    let prog = unsafe {
        let p = g.CreateProgram();
        g.AttachShader(p, vs);
        g.AttachShader(p, fs);
        g.LinkProgram(p);
        g.DeleteShader(vs);
        g.DeleteShader(fs);
        p
    };
    let mut ok = 0i32;
    // SAFETY: queries link status of `prog`.
    unsafe { g.GetProgramiv(prog, gles::LINK_STATUS, &raw mut ok) };
    if ok == 0 {
        // SAFETY: deletes unlinked program.
        unsafe { g.DeleteProgram(prog) };
        return Err("GLES graphics program link failed".to_string());
    }
    Ok(prog)
}

fn compile_gles_compute(g: &gles::Gles2, cs_src: &str) -> Result<gles::types::GLuint, String> {
    let cs = compile_gles_shader(g, gles::COMPUTE_SHADER, cs_src)?;
    // SAFETY: links GLES compute program and deletes shader object.
    let prog = unsafe {
        let p = g.CreateProgram();
        g.AttachShader(p, cs);
        g.LinkProgram(p);
        g.DeleteShader(cs);
        p
    };
    let mut ok = 0i32;
    // SAFETY: queries link status of `prog`.
    unsafe { g.GetProgramiv(prog, gles::LINK_STATUS, &raw mut ok) };
    if ok == 0 {
        // SAFETY: deletes unlinked compute program.
        unsafe { g.DeleteProgram(prog) };
        return Err("GLES compute program link failed".to_string());
    }
    Ok(prog)
}

fn compile_gles_shader(
    g: &gles::Gles2,
    kind: gles::types::GLenum,
    src: &str,
) -> Result<gles::types::GLuint, String> {
    let c_src = CString::new(src).map_err(|e| e.to_string())?;
    let ptr_src = c_src.as_ptr();
    // SAFETY: current GLES context is bound and `ptr_src` is NUL-terminated.
    let s = unsafe {
        let shader = g.CreateShader(kind);
        g.ShaderSource(shader, 1, &raw const ptr_src, ptr::null());
        g.CompileShader(shader);
        shader
    };
    let mut ok = 0i32;
    // SAFETY: queries compile status of `s`.
    unsafe { g.GetShaderiv(s, gles::COMPILE_STATUS, &raw mut ok) };
    if ok == 0 {
        // SAFETY: deletes failed shader.
        unsafe { g.DeleteShader(s) };
        return Err(format!("GLES shader 0x{kind:x} compile failed"));
    }
    Ok(s)
}

fn compile_desktop_program(
    dgl: &gl::Gl,
    vs_src: &str,
    fs_src: &str,
) -> Result<gl::types::GLuint, String> {
    let compile = |kind: gl::types::GLenum, src: &str| -> Result<gl::types::GLuint, String> {
        let c_src = CString::new(src).map_err(|e| e.to_string())?;
        let p = c_src.as_ptr();
        // SAFETY: current Desktop GL context is bound and `p` is NUL-terminated.
        let s = unsafe {
            let shader = dgl.CreateShader(kind);
            dgl.ShaderSource(shader, 1, &raw const p, ptr::null());
            dgl.CompileShader(shader);
            shader
        };
        let mut ok = 0i32;
        // SAFETY: queries compile status of `s`.
        unsafe { dgl.GetShaderiv(s, gl::COMPILE_STATUS, &raw mut ok) };
        if ok == 0 {
            // SAFETY: deletes failed shader.
            unsafe { dgl.DeleteShader(s) };
            return Err(format!("Desktop GL shader 0x{kind:x} compile failed"));
        }
        Ok(s)
    };
    let vs = compile(gl::VERTEX_SHADER, vs_src)?;
    let fs = match compile(gl::FRAGMENT_SHADER, fs_src) {
        Ok(s) => s,
        Err(err) => {
            // SAFETY: deletes vertex shader on fragment compile error.
            unsafe { dgl.DeleteShader(vs) };
            return Err(err);
        }
    };
    // SAFETY: links Desktop GL program and deletes intermediates.
    let prog = unsafe {
        let p = dgl.CreateProgram();
        dgl.AttachShader(p, vs);
        dgl.AttachShader(p, fs);
        dgl.LinkProgram(p);
        dgl.DeleteShader(vs);
        dgl.DeleteShader(fs);
        p
    };
    let mut ok = 0i32;
    // SAFETY: queries link status of `prog`.
    unsafe { dgl.GetProgramiv(prog, gl::LINK_STATUS, &raw mut ok) };
    if ok == 0 {
        // SAFETY: deletes unlinked Desktop GL program.
        unsafe { dgl.DeleteProgram(prog) };
        return Err("Desktop GL program link failed".to_string());
    }
    Ok(prog)
}

fn choose_pbuffer_config(
    e: &egl::Egl,
    dpy: egl::types::EGLDisplay,
    renderable_bit: egl::types::EGLint,
) -> Result<egl::types::EGLConfig, String> {
    let attribs = [
        egl::SURFACE_TYPE as egl::types::EGLint,
        egl::PBUFFER_BIT as egl::types::EGLint,
        egl::RENDERABLE_TYPE as egl::types::EGLint,
        renderable_bit,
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
    // SAFETY: chooses an EGL PBuffer config matching `renderable_bit`.
    if unsafe { e.ChooseConfig(dpy, attribs.as_ptr(), &raw mut cfg, 1, &raw mut num) } == egl::FALSE
        || num == 0
        || cfg.is_null()
    {
        return Err(format!(
            "eglChooseConfig(renderable=0x{renderable_bit:x}) failed"
        ));
    }
    Ok(cfg)
}

fn verify_no_error_context(
    e: &egl::Egl,
    g: &gles::Gles2,
    dpy: egl::types::EGLDisplay,
    cfg: egl::types::EGLConfig,
    surf: egl::types::EGLSurface,
) -> Result<bool, String> {
    // SAFETY: queries EGL display extensions on initialized `dpy`.
    let egl_ext_ptr = unsafe { e.QueryString(dpy, egl::EXTENSIONS as egl::types::EGLint) };
    let egl_exts = if egl_ext_ptr.is_null() {
        String::new()
    } else {
        // SAFETY: driver returned a NUL-terminated static string.
        unsafe { CStr::from_ptr(egl_ext_ptr) }
            .to_string_lossy()
            .into_owned()
    };
    let advertised = has_token(&egl_exts, "EGL_KHR_create_context_no_error");

    let no_err_attribs32 = [
        egl::CONTEXT_MAJOR_VERSION as egl::types::EGLint,
        3,
        egl::CONTEXT_MINOR_VERSION as egl::types::EGLint,
        2,
        EGL_CONTEXT_OPENGL_NO_ERROR_KHR,
        1,
        egl::NONE as egl::types::EGLint,
    ];
    let no_err_attribs31 = [
        egl::CONTEXT_MAJOR_VERSION as egl::types::EGLint,
        3,
        egl::CONTEXT_MINOR_VERSION as egl::types::EGLint,
        1,
        EGL_CONTEXT_OPENGL_NO_ERROR_KHR,
        1,
        egl::NONE as egl::types::EGLint,
    ];
    // SAFETY: attempts creating an ES 3.2 (or ES 3.1 fallback) no-error context on `dpy`.
    let mut ctx = unsafe { e.CreateContext(dpy, cfg, ptr::null(), no_err_attribs32.as_ptr()) };
    if ctx.is_null() && advertised {
        // SAFETY: fallback to ES 3.1 when ES 3.2 is unavailable.
        ctx = unsafe { e.CreateContext(dpy, cfg, ptr::null(), no_err_attribs31.as_ptr()) };
    }
    if !advertised {
        if !ctx.is_null() {
            // SAFETY: destroys unexpected context before returning error.
            unsafe { e.DestroyContext(dpy, ctx) };
            return Err("no_error context succeeded without extension advertised".to_string());
        }
        // SAFETY: queries EGL error code after expected rejection.
        let err = unsafe { e.GetError() };
        if err != egl::BAD_ATTRIBUTE as egl::types::EGLint {
            return Err(format!(
                "expected EGL_BAD_ATTRIBUTE when no_error unsupported, got 0x{err:x}"
            ));
        }
        return Ok(false);
    }

    if ctx.is_null() {
        // SAFETY: queries EGL error code after unexpected failure.
        let err = unsafe { e.GetError() };
        return Err(format!(
            "eglCreateContext(NO_ERROR) failed with 0x{err:x} despite extension advertised"
        ));
    }

    // Verify DEBUG + NO_ERROR mutual exclusion returns EGL_BAD_MATCH.
    let bad_attribs = [
        egl::CONTEXT_MAJOR_VERSION as egl::types::EGLint,
        3,
        EGL_CONTEXT_OPENGL_NO_ERROR_KHR,
        1,
        EGL_CONTEXT_OPENGL_DEBUG_ATTR,
        1,
        egl::NONE as egl::types::EGLint,
    ];
    // SAFETY: validates mutual exclusion per EGL_KHR_create_context_no_error.
    let bad_ctx = unsafe { e.CreateContext(dpy, cfg, ptr::null(), bad_attribs.as_ptr()) };
    if !bad_ctx.is_null() {
        // SAFETY: cleans up both contexts before reporting spec violation.
        unsafe {
            e.DestroyContext(dpy, bad_ctx);
            e.DestroyContext(dpy, ctx);
        }
        return Err("NO_ERROR + DEBUG unexpectedly succeeded".to_string());
    }
    // SAFETY: queries EGL error code after expected mutual-exclusion failure.
    let bad_err = unsafe { e.GetError() };
    if bad_err != egl::BAD_MATCH as egl::types::EGLint {
        // SAFETY: cleans up `ctx`.
        unsafe { e.DestroyContext(dpy, ctx) };
        return Err(format!(
            "expected EGL_BAD_MATCH for NO_ERROR+DEBUG, got 0x{bad_err:x}"
        ));
    }

    // SAFETY: binds `ctx` to verify `GL_KHR_no_error` and `GL_CONTEXT_FLAG_NO_ERROR_BIT`.
    if unsafe { e.MakeCurrent(dpy, surf, surf, ctx) } == egl::FALSE {
        // SAFETY: destroys `ctx` on make-current failure.
        unsafe { e.DestroyContext(dpy, ctx) };
        return Err("eglMakeCurrent(no_error) failed".to_string());
    }
    let gl_exts = query_gles_extensions(g);
    let mut ctx_flags = 0i32;
    // SAFETY: queries `GL_CONTEXT_FLAGS` on current ES 3.2 no-error context.
    unsafe { g.GetIntegerv(gles::CONTEXT_FLAGS, &raw mut ctx_flags) };
    // SAFETY: queries `glGetError` on no-error context.
    let gl_err = unsafe { g.GetError() };
    // SAFETY: unbinds and destroys temporary no-error context.
    unsafe {
        let _ = e.MakeCurrent(dpy, ptr::null(), ptr::null(), ptr::null());
        let _ = e.DestroyContext(dpy, ctx);
    }

    if !has_token(&gl_exts, "GL_KHR_no_error") {
        return Err("no_error context missing GL_KHR_no_error extension".to_string());
    }
    if (ctx_flags & GL_CONTEXT_FLAG_NO_ERROR_BIT) == 0 {
        return Err(format!(
            "no_error context GL_CONTEXT_FLAGS=0x{ctx_flags:x} missing NO_ERROR_BIT"
        ));
    }
    if gl_err != gles::NO_ERROR {
        return Err(format!("no_error context reported glGetError=0x{gl_err:x}"));
    }
    Ok(true)
}

struct GlesCleanup<'a> {
    g: &'a gles::Gles2,
    mapped: bool,
    vbo: u32,
    vao: u32,
    gfx_prog: u32,
    comp_prog: u32,
}

impl Drop for GlesCleanup<'_> {
    fn drop(&mut self) {
        // SAFETY: current GLES context is bound while this guard lives.
        unsafe {
            if self.mapped && self.vbo != 0 {
                self.g.BindBuffer(gles::ARRAY_BUFFER, self.vbo);
                let _ = self.g.UnmapBuffer(gles::ARRAY_BUFFER);
            }
            if self.vbo != 0 {
                self.g.DeleteBuffers(1, &raw const self.vbo);
            }
            if self.vao != 0 {
                self.g.DeleteVertexArrays(1, &raw const self.vao);
            }
            if self.gfx_prog != 0 {
                self.g.DeleteProgram(self.gfx_prog);
            }
            if self.comp_prog != 0 {
                self.g.DeleteProgram(self.comp_prog);
            }
        }
    }
}

fn verify_gles_buffer_storage(
    loaded_gles: &LoadedGles,
    frames: u32,
    samples_ns: &mut Vec<u64>,
    loop_ns: &mut u64,
    checksum: &mut u64,
) -> Result<(bool, u32), String> {
    let g = &loaded_gles.api;
    let exts = query_gles_extensions(g);
    if !has_token(&exts, "GL_EXT_buffer_storage") || !g.BufferStorageEXT.is_loaded() {
        return Ok((false, loaded_gles.drain_errors()));
    }

    let mut guard = GlesCleanup {
        g,
        mapped: false,
        vbo: 0,
        vao: 0,
        gfx_prog: 0,
        comp_prog: 0,
    };
    guard.gfx_prog = compile_gles_program(g, GLES_VS, GLES_FS)?;
    guard.comp_prog = compile_gles_compute(g, GLES_CS)?;

    let mut init_buf = [0u8; 4096];
    let init_verts = fullscreen_triangle(0.5, 0.25, 0.75, 1.0);
    // SAFETY: `init_verts` is 72 bytes, strictly within `init_buf`.
    unsafe {
        ptr::copy_nonoverlapping(
            init_verts.as_ptr().cast::<u8>(),
            init_buf.as_mut_ptr(),
            std::mem::size_of_val(&init_verts),
        );
    }
    let flags = gles::DYNAMIC_STORAGE_BIT_EXT
        | gles::MAP_READ_BIT
        | gles::MAP_WRITE_BIT
        | gles::MAP_PERSISTENT_BIT_EXT
        | gles::MAP_COHERENT_BIT_EXT;

    // SAFETY: creates VAO + persistent coherent external VBO with non-null initial `data`.
    unsafe {
        g.GenVertexArrays(1, &raw mut guard.vao);
        g.BindVertexArray(guard.vao);
        g.GenBuffers(1, &raw mut guard.vbo);
        g.BindBuffer(gles::ARRAY_BUFFER, guard.vbo);
        g.BufferStorageEXT(gles::ARRAY_BUFFER, 4096, init_buf.as_ptr().cast(), flags);
    }
    let mut immutable = 0i32;
    let mut out_flags = 0i32;
    // SAFETY: queries immutable storage parameters on bound VBO.
    unsafe {
        g.GetBufferParameteriv(
            gles::ARRAY_BUFFER,
            gles::BUFFER_IMMUTABLE_STORAGE_EXT,
            &raw mut immutable,
        );
        g.GetBufferParameteriv(
            gles::ARRAY_BUFFER,
            gles::BUFFER_STORAGE_FLAGS_EXT,
            &raw mut out_flags,
        );
    }
    if immutable != i32::from(gles::TRUE) || (out_flags as u32) != flags {
        return Err(format!(
            "buffer storage params mismatch: immutable={immutable} flags=0x{out_flags:x}"
        ));
    }

    // Spec check: glBufferData on immutable buffer must generate GL_INVALID_OPERATION.
    // SAFETY: intentionally calls `glBufferData` on immutable buffer and drains error.
    let imm_err = unsafe {
        g.BufferData(gles::ARRAY_BUFFER, 64, ptr::null(), gles::STATIC_DRAW);
        g.GetError()
    };
    if imm_err != gles::INVALID_OPERATION {
        return Err(format!(
            "expected GL_INVALID_OPERATION on immutable glBufferData, got 0x{imm_err:x}"
        ));
    }

    // SAFETY: configures vertex attributes and draws once using the initial data uploaded by `glBufferStorageEXT`.
    let mut px = [0u8; 4];
    unsafe {
        g.EnableVertexAttribArray(0);
        g.VertexAttribPointer(
            0,
            2,
            gles::FLOAT,
            gles::FALSE,
            std::mem::size_of::<Vertex>() as i32,
            ptr::null(),
        );
        g.EnableVertexAttribArray(1);
        g.VertexAttribPointer(
            1,
            4,
            gles::FLOAT,
            gles::FALSE,
            std::mem::size_of::<Vertex>() as i32,
            (2 * std::mem::size_of::<f32>()) as *const c_void,
        );
        g.Viewport(0, 0, 64, 64);
        g.UseProgram(guard.gfx_prog);
        g.ClearColor(0.0, 0.0, 0.0, 1.0);
        g.Clear(gles::COLOR_BUFFER_BIT);
        g.DrawArrays(gles::TRIANGLES, 0, 3);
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
    if px[0].abs_diff(128) > 4 || px[1].abs_diff(64) > 4 || px[2].abs_diff(191) > 4 || px[3] < 250 {
        return Err(format!(
            "glBufferStorageEXT initial data mismatch: got={px:?} expect~[128,64,191,255]"
        ));
    }
    *checksum = fnv1a64_extend(*checksum, &px);

    let map_access = gles::MAP_READ_BIT
        | gles::MAP_WRITE_BIT
        | gles::MAP_PERSISTENT_BIT_EXT
        | gles::MAP_COHERENT_BIT_EXT;
    // SAFETY: maps 4096-byte persistent coherent buffer once for multi-frame direct CPU writes.
    let mapped = unsafe { g.MapBufferRange(gles::ARRAY_BUFFER, 0, 4096, map_access) };
    if mapped.is_null() {
        return Err("glMapBufferRange(PERSISTENT|COHERENT) returned null".to_string());
    }
    guard.mapped = true;
    let mut queried_ptr: *mut c_void = ptr::null_mut();
    // SAFETY: queries `GL_BUFFER_MAP_POINTER` on mapped VBO.
    unsafe {
        g.GetBufferPointerv(
            gles::ARRAY_BUFFER,
            gles::BUFFER_MAP_POINTER,
            &raw mut queried_ptr,
        )
    };
    if queried_ptr != mapped {
        return Err("glGetBufferPointerv mismatch on persistent buffer".to_string());
    }

    let t_loop = Instant::now();
    for f in 0..frames.max(4) {
        let t0 = Instant::now();
        let (r, gr, b) = match f % 3 {
            0 => (1.0f32, 0.0f32, 0.0f32),
            1 => (0.0f32, 1.0f32, 0.0f32),
            _ => (0.0f32, 0.0f32, 1.0f32),
        };
        let verts = fullscreen_triangle(r, gr, b, 1.0);
        // SAFETY: overwrites persistently mapped VBO without unmap/flush and draws.
        unsafe {
            ptr::copy_nonoverlapping(
                verts.as_ptr().cast::<u8>(),
                mapped.cast::<u8>(),
                std::mem::size_of_val(&verts),
            );
            fence(Ordering::Release);
            g.ClearColor(0.0, 0.0, 0.0, 1.0);
            g.Clear(gles::COLOR_BUFFER_BIT);
            g.DrawArrays(gles::TRIANGLES, 0, 3);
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
        let expect = [(r * 255.0) as u8, (gr * 255.0) as u8, (b * 255.0) as u8];
        if px[0].abs_diff(expect[0]) > 4
            || px[1].abs_diff(expect[1]) > 4
            || px[2].abs_diff(expect[2]) > 4
            || px[3] < 250
        {
            return Err(format!(
                "persistent VBO pixel mismatch at frame {f}: got={px:?} expect={expect:?}"
            ));
        }
        *checksum = fnv1a64_extend(*checksum, &px);
        samples_ns.push(t0.elapsed().as_nanos() as u64);
    }
    *loop_ns = t_loop.elapsed().as_nanos() as u64;

    // Verify glBufferSubData on persistently mapped buffer with DYNAMIC_STORAGE_BIT_EXT.
    let yellow = fullscreen_triangle(1.0, 1.0, 0.0, 1.0);
    // SAFETY: updates persistently mapped dynamic-storage VBO via `glBufferSubData` and verifies pixel.
    unsafe {
        g.BufferSubData(
            gles::ARRAY_BUFFER,
            0,
            std::mem::size_of_val(&yellow) as isize,
            yellow.as_ptr().cast(),
        );
        g.Clear(gles::COLOR_BUFFER_BIT);
        g.DrawArrays(gles::TRIANGLES, 0, 3);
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
    if px[0] < 250 || px[1] < 250 || px[2] > 5 || px[3] < 250 {
        return Err(format!(
            "glBufferSubData on persistent VBO failed: px={px:?}"
        ));
    }
    *checksum = fnv1a64_extend(*checksum, &px);

    // Verify GPU compute coherent SSBO write -> CPU direct-mmap readback.
    // SAFETY: `mapped` is 4096 bytes (`1024` u32s); indices 256..258 lie inside bounds.
    let (w0, w1) = unsafe {
        let words = mapped.cast::<u32>().add(256);
        ptr::write_volatile(words, 0x1122_3344);
        ptr::write_volatile(words.add(1), 0x5566_7788);
        fence(Ordering::SeqCst);
        g.UseProgram(guard.comp_prog);
        g.BindBufferBase(gles::SHADER_STORAGE_BUFFER, 0, guard.vbo);
        g.DispatchCompute(1, 1, 1);
        g.MemoryBarrier(gles::CLIENT_MAPPED_BUFFER_BARRIER_BIT_EXT);
        g.Finish();
        fence(Ordering::Acquire);
        (ptr::read_volatile(words), ptr::read_volatile(words.add(1)))
    };
    if w0 != 0xA55A_1337 || w1 != 0xCAFE_BABE {
        return Err(format!(
            "compute SSBO GPU->CPU coherency mismatch: got=(0x{w0:08x}, 0x{w1:08x})"
        ));
    }
    *checksum = fnv1a64_extend(*checksum, &w0.to_le_bytes());
    *checksum = fnv1a64_extend(*checksum, &w1.to_le_bytes());

    drop(guard);
    Ok((true, loaded_gles.drain_errors()))
}

struct RestoreGlesApiGuard<'a> {
    e: &'a egl::Egl,
    dpy: egl::types::EGLDisplay,
    surf: egl::types::EGLSurface,
    ctx: egl::types::EGLContext,
}

impl Drop for RestoreGlesApiGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: unbinds and tears down Desktop GL handles and always restores `EGL_OPENGL_ES_API`.
        unsafe {
            let _ = self
                .e
                .MakeCurrent(self.dpy, ptr::null(), ptr::null(), ptr::null());
            if !self.ctx.is_null() {
                let _ = self.e.DestroyContext(self.dpy, self.ctx);
            }
            if !self.surf.is_null() {
                let _ = self.e.DestroySurface(self.dpy, self.surf);
            }
            let _ = self.e.BindAPI(egl::OPENGL_ES_API);
        }
    }
}

struct DesktopGlCleanup<'a> {
    dgl: &'a gl::Gl,
    mapped: bool,
    vbo: u32,
    vao: u32,
    prog: u32,
}

impl Drop for DesktopGlCleanup<'_> {
    fn drop(&mut self) {
        // SAFETY: Desktop GL context is current while this guard lives.
        unsafe {
            if self.mapped && self.vbo != 0 {
                self.dgl.BindBuffer(gl::ARRAY_BUFFER, self.vbo);
                let _ = self.dgl.UnmapBuffer(gl::ARRAY_BUFFER);
            }
            if self.vbo != 0 {
                self.dgl.DeleteBuffers(1, &raw const self.vbo);
            }
            if self.vao != 0 {
                self.dgl.DeleteVertexArrays(1, &raw const self.vao);
            }
            if self.prog != 0 {
                self.dgl.DeleteProgram(self.prog);
            }
        }
    }
}

fn verify_desktop_arb_buffer_storage(
    loaded_egl: &LoadedEgl,
    dpy: egl::types::EGLDisplay,
    expect_arb: bool,
    checksum: &mut u64,
) -> Result<(bool, u32), String> {
    let e = &loaded_egl.api;
    // SAFETY: binds Desktop OpenGL API (MobileGlues).
    if unsafe { e.BindAPI(egl::OPENGL_API) } == egl::FALSE {
        return Err("eglBindAPI(EGL_OPENGL_API) failed".to_string());
    }
    let mut egl_guard = RestoreGlesApiGuard {
        e,
        dpy,
        surf: ptr::null(),
        ctx: ptr::null(),
    };
    let cfg = choose_pbuffer_config(e, dpy, egl::OPENGL_BIT as egl::types::EGLint)?;
    let pbuf_attribs = [
        egl::WIDTH as egl::types::EGLint,
        64,
        egl::HEIGHT as egl::types::EGLint,
        64,
        egl::NONE as egl::types::EGLint,
    ];
    // SAFETY: creates Desktop GL 64x64 PBuffer.
    egl_guard.surf = unsafe { e.CreatePbufferSurface(dpy, cfg, pbuf_attribs.as_ptr()) };
    if egl_guard.surf.is_null() {
        return Err("Desktop GL eglCreatePbufferSurface failed".to_string());
    }
    let ctx_attribs = [
        egl::CONTEXT_MAJOR_VERSION as egl::types::EGLint,
        3,
        egl::CONTEXT_MINOR_VERSION as egl::types::EGLint,
        3,
        egl::NONE as egl::types::EGLint,
    ];
    // SAFETY: creates Desktop GL 3.3 context.
    egl_guard.ctx = unsafe { e.CreateContext(dpy, cfg, ptr::null(), ctx_attribs.as_ptr()) };
    if egl_guard.ctx.is_null() {
        return Err("Desktop GL eglCreateContext failed".to_string());
    }
    // SAFETY: binds Desktop GL context.
    if unsafe { e.MakeCurrent(dpy, egl_guard.surf, egl_guard.surf, egl_guard.ctx) } == egl::FALSE {
        return Err("Desktop GL eglMakeCurrent failed".to_string());
    }

    let loaded_gl = LoadedDesktopGl::load(loaded_egl)?;
    let dgl = &loaded_gl.api;
    let _ = loaded_gl.drain_errors();
    let exts = query_desktop_extensions(dgl);
    let has_arb = has_token(&exts, "GL_ARB_buffer_storage") && dgl.BufferStorage.is_loaded();
    if has_arb != expect_arb {
        return Err(format!(
            "MobileGlues GL_ARB_buffer_storage={has_arb} disagrees with GLES GL_EXT_buffer_storage={expect_arb}"
        ));
    }
    if !has_arb {
        return Ok((false, loaded_gl.drain_errors()));
    }

    let mut gl_guard = DesktopGlCleanup {
        dgl,
        mapped: false,
        vbo: 0,
        vao: 0,
        prog: 0,
    };
    gl_guard.prog = compile_desktop_program(dgl, DESKTOP_VS, DESKTOP_FS)?;
    let flags = gl::MAP_WRITE_BIT | gl::MAP_PERSISTENT_BIT | gl::MAP_COHERENT_BIT;
    // SAFETY: allocates persistent coherent Desktop GL VBO via `glBufferStorage`.
    let mapped = unsafe {
        dgl.GenVertexArrays(1, &raw mut gl_guard.vao);
        dgl.BindVertexArray(gl_guard.vao);
        dgl.GenBuffers(1, &raw mut gl_guard.vbo);
        dgl.BindBuffer(gl::ARRAY_BUFFER, gl_guard.vbo);
        dgl.BufferStorage(gl::ARRAY_BUFFER, 4096, ptr::null(), flags);
        dgl.MapBufferRange(gl::ARRAY_BUFFER, 0, 4096, flags)
    };
    if mapped.is_null() {
        return Err("Desktop GL glMapBufferRange(PERSISTENT|COHERENT) returned null".to_string());
    }
    gl_guard.mapped = true;

    // SAFETY: configures Desktop GL VAO attributes and renders two consecutive frames via direct pointer writes.
    let mut px = [0u8; 4];
    unsafe {
        dgl.EnableVertexAttribArray(0);
        dgl.VertexAttribPointer(
            0,
            2,
            gl::FLOAT,
            gl::FALSE,
            std::mem::size_of::<Vertex>() as i32,
            ptr::null(),
        );
        dgl.EnableVertexAttribArray(1);
        dgl.VertexAttribPointer(
            1,
            4,
            gl::FLOAT,
            gl::FALSE,
            std::mem::size_of::<Vertex>() as i32,
            (2 * std::mem::size_of::<f32>()) as *const c_void,
        );
        dgl.Viewport(0, 0, 64, 64);
        dgl.UseProgram(gl_guard.prog);
        for (r, gr, b) in [(1.0f32, 0.0, 1.0), (0.0, 1.0, 1.0)] {
            let verts = fullscreen_triangle(r, gr, b, 1.0);
            ptr::copy_nonoverlapping(
                verts.as_ptr().cast::<u8>(),
                mapped.cast::<u8>(),
                std::mem::size_of_val(&verts),
            );
            fence(Ordering::Release);
            dgl.ClearColor(0.0, 0.0, 0.0, 1.0);
            dgl.Clear(gl::COLOR_BUFFER_BIT);
            dgl.DrawArrays(gl::TRIANGLES, 0, 3);
            dgl.Finish();
            dgl.ReadPixels(
                32,
                32,
                1,
                1,
                gl::RGBA,
                gl::UNSIGNED_BYTE,
                px.as_mut_ptr().cast(),
            );
            let expect = [(r * 255.0) as u8, (gr * 255.0) as u8, (b * 255.0) as u8];
            if px[0].abs_diff(expect[0]) > 4
                || px[1].abs_diff(expect[1]) > 4
                || px[2].abs_diff(expect[2]) > 4
                || px[3] < 250
            {
                return Err(format!(
                    "Desktop GL persistent VBO pixel mismatch: got={px:?} expect={expect:?}"
                ));
            }
            *checksum = fnv1a64_extend(*checksum, &px);
        }
    }
    drop(gl_guard);
    Ok((true, loaded_gl.drain_errors()))
}

pub fn run_persistent_buffer_storage(
    loaded_egl: &LoadedEgl,
    loaded_gles: &LoadedGles,
    frames: u32,
) -> BenchRecord {
    const CASE: &str = "persistent_buffer_storage";
    match run_inner(loaded_egl, loaded_gles, frames) {
        Ok(rec) => rec,
        Err(err) => BenchRecord::failure(CASE, err),
    }
}

fn run_inner(
    loaded_egl: &LoadedEgl,
    loaded_gles: &LoadedGles,
    frames: u32,
) -> Result<BenchRecord, String> {
    let e = &loaded_egl.api;
    let g = &loaded_gles.api;
    // SAFETY: acquires and initializes default EGL display.
    let dpy = unsafe { e.GetDisplay(ptr::null_mut()) };
    if dpy.is_null() {
        return Err("eglGetDisplay returned NO_DISPLAY".to_string());
    }
    let (mut maj, mut min) = (0, 0);
    // SAFETY: initializes EGL display and selects OpenGL ES API.
    if unsafe { e.Initialize(dpy, &raw mut maj, &raw mut min) } == egl::FALSE {
        return Err("eglInitialize failed".to_string());
    }
    // SAFETY: binds GLES API before ES config/context creation.
    let _ = unsafe { e.BindAPI(egl::OPENGL_ES_API) };

    let cfg = choose_pbuffer_config(e, dpy, egl::OPENGL_ES3_BIT as egl::types::EGLint)?;
    let pbuf_attribs = [
        egl::WIDTH as egl::types::EGLint,
        64,
        egl::HEIGHT as egl::types::EGLint,
        64,
        egl::NONE as egl::types::EGLint,
    ];
    // SAFETY: creates 64x64 PBuffer for GLES persistent buffer probe.
    let surf = unsafe { e.CreatePbufferSurface(dpy, cfg, pbuf_attribs.as_ptr()) };
    if surf.is_null() {
        return Err("eglCreatePbufferSurface(GLES) failed".to_string());
    }

    let no_error_ok = match verify_no_error_context(e, g, dpy, cfg, surf) {
        Ok(v) => v,
        Err(err) => {
            // SAFETY: destroys PBuffer on error.
            unsafe {
                let _ = e.DestroySurface(dpy, surf);
            }
            return Err(err);
        }
    };

    let ctx_attribs32 = [
        egl::CONTEXT_MAJOR_VERSION as egl::types::EGLint,
        3,
        egl::CONTEXT_MINOR_VERSION as egl::types::EGLint,
        2,
        egl::NONE as egl::types::EGLint,
    ];
    let ctx_attribs31 = [
        egl::CONTEXT_MAJOR_VERSION as egl::types::EGLint,
        3,
        egl::CONTEXT_MINOR_VERSION as egl::types::EGLint,
        1,
        egl::NONE as egl::types::EGLint,
    ];
    // SAFETY: creates ES 3.2 (or ES 3.1 fallback) context.
    let mut ctx = unsafe { e.CreateContext(dpy, cfg, ptr::null(), ctx_attribs32.as_ptr()) };
    if ctx.is_null() {
        // SAFETY: fallback to ES 3.1 context.
        ctx = unsafe { e.CreateContext(dpy, cfg, ptr::null(), ctx_attribs31.as_ptr()) };
    }
    if ctx.is_null() {
        // SAFETY: cleans up PBuffer on context creation failure.
        unsafe {
            let _ = e.DestroySurface(dpy, surf);
        }
        return Err("eglCreateContext(GLES 3.1/3.2) failed".to_string());
    }
    // SAFETY: binds GLES context.
    if unsafe { e.MakeCurrent(dpy, surf, surf, ctx) } == egl::FALSE {
        // SAFETY: cleans up context and PBuffer.
        unsafe {
            let _ = e.DestroyContext(dpy, ctx);
            let _ = e.DestroySurface(dpy, surf);
        }
        return Err("eglMakeCurrent(GLES 3.1/3.2) failed".to_string());
    }

    let mut samples_ns = Vec::with_capacity(frames.max(4) as usize);
    let mut loop_ns = 0u64;
    let mut checksum = FNV1A_INIT;
    let gles_res = verify_gles_buffer_storage(
        loaded_gles,
        frames,
        &mut samples_ns,
        &mut loop_ns,
        &mut checksum,
    );

    // SAFETY: unbinds and destroys GLES context and surface before Desktop GL test.
    unsafe {
        let _ = e.MakeCurrent(dpy, ptr::null(), ptr::null(), ptr::null());
        let _ = e.DestroyContext(dpy, ctx);
        let _ = e.DestroySurface(dpy, surf);
    }

    let (gles_ext_ok, gles_errors) = gles_res?;
    let (desktop_arb_ok, desktop_errors) =
        verify_desktop_arb_buffer_storage(loaded_egl, dpy, gles_ext_ok, &mut checksum)?;
    let gl_errors = gles_errors + desktop_errors;

    let _ = writeln!(
        std::io::stderr(),
        "persistent_buffer_storage: no_error={no_error_ok} gles_ext={gles_ext_ok} desktop_arb={desktop_arb_ok}"
    );
    let _ = std::io::stderr().flush();

    Ok(BenchRecord {
        case: "persistent_buffer_storage".to_string(),
        ok: gl_errors == 0,
        checksum,
        timing: TimingStats::from_samples_ns(&samples_ns, loop_ns),
        gl_errors,
        live_contexts: None,
        target_contexts: None,
        gbm_checksum: None,
        error: None,
    })
}
