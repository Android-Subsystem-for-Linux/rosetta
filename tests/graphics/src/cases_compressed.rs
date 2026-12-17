//! Hardware compressed texture passthrough verification (`compressed_textures`).
//!
//! Exercises `GL_COMPRESSED_RGB8_ETC2` on a 6x6 NPOT texture with a 3-level mipmap chain
//! (`6x6`, `3x3`, `1x1`) plus non-4-aligned `glCompressedTexSubImage2D` updates, and
//! `GL_COMPRESSED_RGBA_ASTC_4x4` void-extent blocks with `glCompressedTexSubImage2D` updates.

use crate::cases_core::{EglEnv, compile_program, create_rgba_fbo};
use crate::gl_sys::{LoadedEgl, LoadedGles, egl, gles};
use crate::stats::{BenchRecord, FNV1A_INIT, TimingStats, fnv1a64_extend};
use std::ffi::{CStr, c_char};
use std::ptr;
use std::time::Instant;

const QUAD_VS: &str = concat!(
    "attribute vec2 a_pos;\n",
    "attribute vec2 a_uv;\n",
    "varying vec2 v_uv;\n",
    "void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }\n",
);

const QUAD_FS: &str = concat!(
    "precision mediump float;\n",
    "varying vec2 v_uv;\n",
    "uniform sampler2D u_tex;\n",
    "void main() { gl_FragColor = texture2D(u_tex, v_uv); }\n",
);

/// Builds an 8-byte ETC2 differential solid-color block (`diff=1, flip=0, dRGB=0, table=0, idx=0`).
/// Each 5-bit component expands to `(c5 << 3) | (c5 >> 2)` plus table-0 `+2` modifier.
fn etc2_solid_block(r5: u8, g5: u8, b5: u8) -> ([u8; 8], [u8; 3]) {
    let expand = |c5: u8| -> u8 {
        let base = (c5 << 3) | (c5 >> 2);
        base.saturating_add(2)
    };
    let block = [r5 << 3, g5 << 3, b5 << 3, 0x02, 0, 0, 0, 0];
    (block, [expand(r5), expand(g5), expand(b5)])
}

/// Builds a 16-byte ASTC LDR void-extent constant-color block (Khronos ASTC spec §C.2.23).
fn astc_solid_block(r: u8, g: u8, b: u8, a: u8) -> [u8; 16] {
    [
        0xFC, 0xFD, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, r, r, g, g, b, b, a, a,
    ]
}

fn has_astc_support(g: &gles::Gles2) -> bool {
    let mut num = 0i32;
    // SAFETY: current GLES context is bound.
    unsafe { g.GetIntegerv(gles::NUM_COMPRESSED_TEXTURE_FORMATS, &raw mut num) };
    if num > 0 {
        let mut fmts = vec![0i32; num as usize];
        // SAFETY: `fmts` has length `num`.
        unsafe { g.GetIntegerv(gles::COMPRESSED_TEXTURE_FORMATS, fmts.as_mut_ptr()) };
        if fmts.contains(&(gles::COMPRESSED_RGBA_ASTC_4x4 as i32)) {
            return true;
        }
    }
    // SAFETY: `glGetString(GL_EXTENSIONS)` returns a NUL-terminated static string or null.
    let ext_ptr = unsafe { g.GetString(gles::EXTENSIONS) };
    if ext_ptr.is_null() {
        return false;
    }
    // SAFETY: verified non-null NUL-terminated C string from driver.
    let exts = unsafe { CStr::from_ptr(ext_ptr.cast::<c_char>()) }.to_string_lossy();
    exts.contains("GL_KHR_texture_compression_astc_ldr")
}

fn sample_tex_to_fbo(
    g: &gles::Gles2,
    fbo: gles::types::GLuint,
    prog: gles::types::GLuint,
    tex: gles::types::GLuint,
    out: &mut [u8],
) {
    const VERTS: [f32; 16] = [
        -1.0, -1.0, 0.0, 0.0, 1.0, -1.0, 1.0, 0.0, -1.0, 1.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0,
    ];
    // SAFETY: `fbo`, `prog`, and `tex` are valid in the current context; `out` holds 16x16 RGBA8.
    unsafe {
        let pos = g.GetAttribLocation(prog, c"a_pos".as_ptr());
        let uv = g.GetAttribLocation(prog, c"a_uv".as_ptr());
        let loc = g.GetUniformLocation(prog, c"u_tex".as_ptr());
        g.BindFramebuffer(gles::FRAMEBUFFER, fbo);
        g.Viewport(0, 0, 16, 16);
        g.UseProgram(prog);
        g.ActiveTexture(gles::TEXTURE0);
        g.BindTexture(gles::TEXTURE_2D, tex);
        g.Uniform1i(loc, 0);
        g.BindBuffer(gles::ARRAY_BUFFER, 0);
        g.EnableVertexAttribArray(pos as u32);
        g.EnableVertexAttribArray(uv as u32);
        g.VertexAttribPointer(
            pos as u32,
            2,
            gles::FLOAT,
            gles::FALSE,
            16,
            VERTS.as_ptr().cast(),
        );
        g.VertexAttribPointer(
            uv as u32,
            2,
            gles::FLOAT,
            gles::FALSE,
            16,
            VERTS.as_ptr().add(2).cast(),
        );
        g.DrawArrays(gles::TRIANGLE_STRIP, 0, 4);
        g.DisableVertexAttribArray(pos as u32);
        g.DisableVertexAttribArray(uv as u32);
        g.ReadPixels(
            0,
            0,
            16,
            16,
            gles::RGBA,
            gles::UNSIGNED_BYTE,
            out.as_mut_ptr().cast(),
        );
    }
}

fn check_pixel(buf: &[u8], x: usize, y: usize, want: [u8; 4], label: &str) -> Result<(), String> {
    let idx = (y * 16 + x) * 4;
    let got = [buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]];
    if got[0].abs_diff(want[0]) > 2
        || got[1].abs_diff(want[1]) > 2
        || got[2].abs_diff(want[2]) > 2
        || got[3].abs_diff(want[3]) > 2
    {
        return Err(format!("{label} at ({x},{y}): got={got:?} want={want:?}"));
    }
    Ok(())
}

pub fn run_compressed_textures(
    loaded_egl: &LoadedEgl,
    loaded_gles: &LoadedGles,
    env: &EglEnv,
    frames: u32,
) -> BenchRecord {
    let case = "compressed_textures";
    let t_all = Instant::now();
    match run_inner(loaded_egl, loaded_gles, env, frames.max(16)) {
        Ok((checksum, gl_errors, samples_ns)) => BenchRecord {
            case: case.to_string(),
            ok: gl_errors == 0,
            checksum,
            timing: TimingStats::from_samples_ns(&samples_ns, t_all.elapsed().as_nanos() as u64),
            gl_errors,
            live_contexts: None,
            target_contexts: None,
            gbm_checksum: None,
            error: if gl_errors == 0 {
                None
            } else {
                Some(format!("reported {gl_errors} GL errors"))
            },
        },
        Err(err) => BenchRecord::failure(case, err),
    }
}

struct CompressedAssets {
    etc2_l0: [u8; 32],
    blk_a: [u8; 8],
    blk_b: [u8; 8],
    blk_c: [u8; 8],
    blk_d: [u8; 8],
    rgb_a: [u8; 3],
    rgb_b: [u8; 3],
    rgb_c: [u8; 3],
    rgb_d: [u8; 3],
    astc_img: [u8; 64],
    astc_f: [u8; 16],
}

impl CompressedAssets {
    fn new() -> Self {
        let (blk_a, rgb_a) = etc2_solid_block(24, 8, 4);
        let (blk_b, rgb_b) = etc2_solid_block(4, 24, 8);
        let (blk_c, rgb_c) = etc2_solid_block(8, 4, 24);
        let (blk_d, rgb_d) = etc2_solid_block(28, 24, 4);
        let mut etc2_l0 = [0u8; 32];
        for chunk in etc2_l0.as_chunks_mut::<8>().0 {
            *chunk = blk_a;
        }
        let astc_e = astc_solid_block(64, 192, 128, 255);
        let astc_f = astc_solid_block(224, 96, 160, 255);
        let mut astc_img = [0u8; 64];
        for chunk in astc_img.as_chunks_mut::<16>().0 {
            *chunk = astc_e;
        }
        Self {
            etc2_l0,
            blk_a,
            blk_b,
            blk_c,
            blk_d,
            rgb_a,
            rgb_b,
            rgb_c,
            rgb_d,
            astc_img,
            astc_f,
        }
    }
}

fn check_gl(g: &gles::Gles2, step: &str) -> Result<(), String> {
    // SAFETY: current GLES context is bound.
    let err = unsafe { g.GetError() };
    if err != gles::NO_ERROR {
        return Err(format!("{step}: glGetError=0x{err:x}"));
    }
    Ok(())
}

fn upload_etc2_mips(
    g: &gles::Gles2,
    tex: gles::types::GLuint,
    a: &CompressedAssets,
    check: bool,
) -> Result<(), String> {
    let etc2 = gles::COMPRESSED_RGB8_ETC2;
    // SAFETY: uploads NPOT 6x6 + 3x3 + 1x1 ETC2 mipmap chain and exercises NPOT sub-updates.
    unsafe {
        g.BindTexture(gles::TEXTURE_2D, tex);
        g.TexParameteri(
            gles::TEXTURE_2D,
            gles::TEXTURE_MIN_FILTER,
            gles::NEAREST_MIPMAP_NEAREST as i32,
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
        g.CompressedTexImage2D(
            gles::TEXTURE_2D,
            0,
            etc2,
            6,
            6,
            0,
            32,
            a.etc2_l0.as_ptr().cast(),
        );
    }
    if check {
        check_gl(g, "etc2_image_l0")?;
    }
    // SAFETY: uploads remaining mip levels and NPOT sub-images.
    unsafe {
        g.CompressedTexImage2D(
            gles::TEXTURE_2D,
            1,
            etc2,
            3,
            3,
            0,
            8,
            a.blk_a.as_ptr().cast(),
        );
        g.CompressedTexImage2D(
            gles::TEXTURE_2D,
            2,
            etc2,
            1,
            1,
            0,
            8,
            a.blk_a.as_ptr().cast(),
        );
    }
    if check {
        check_gl(g, "etc2_image_l1_l2")?;
    }
    // SAFETY: updates aligned 4x4 sub-tile inside 6x6 NPOT level 0, plus non-4-aligned full
    // mip levels 1 (3x3) and 2 (1x1) that exercise host TextureData mip-dimension tracking.
    unsafe {
        g.CompressedTexSubImage2D(
            gles::TEXTURE_2D,
            0,
            0,
            0,
            4,
            4,
            etc2,
            8,
            a.blk_b.as_ptr().cast(),
        );
    }
    if check {
        check_gl(g, "etc2_sub_l0")?;
    }
    // SAFETY: updates mip levels 1 (3x3) and 2 (1x1).
    unsafe {
        g.CompressedTexSubImage2D(
            gles::TEXTURE_2D,
            1,
            0,
            0,
            3,
            3,
            etc2,
            8,
            a.blk_c.as_ptr().cast(),
        );
        g.CompressedTexSubImage2D(
            gles::TEXTURE_2D,
            2,
            0,
            0,
            1,
            1,
            etc2,
            8,
            a.blk_d.as_ptr().cast(),
        );
        g.TexParameteri(gles::TEXTURE_2D, gles::TEXTURE_BASE_LEVEL, 0);
        g.TexParameteri(gles::TEXTURE_2D, gles::TEXTURE_MAX_LEVEL, 0);
    }
    if check {
        check_gl(g, "etc2_sub_l1_l2")?;
    }
    Ok(())
}

fn verify_etc2_iter(
    g: &gles::Gles2,
    fbo: gles::types::GLuint,
    prog: gles::types::GLuint,
    tex: gles::types::GLuint,
    a: &CompressedAssets,
    check: bool,
    checksum: &mut u64,
) -> Result<(), String> {
    let mut pixels = [0u8; 16 * 16 * 4];
    upload_etc2_mips(g, tex, a, check)?;
    sample_tex_to_fbo(g, fbo, prog, tex, &mut pixels);
    if check {
        check_pixel(
            &pixels,
            2,
            2,
            [a.rgb_b[0], a.rgb_b[1], a.rgb_b[2], 255],
            "etc2_l0_sub_4x4",
        )?;
        check_pixel(
            &pixels,
            14,
            14,
            [a.rgb_a[0], a.rgb_a[1], a.rgb_a[2], 255],
            "etc2_l0_npot_edge",
        )?;
        *checksum = fnv1a64_extend(*checksum, &pixels);
    }
    for (lvl, rgb, tag) in [(1, a.rgb_c, "etc2_l1_3x3"), (2, a.rgb_d, "etc2_l2_1x1")] {
        // SAFETY: selects mip level `lvl` for sampling.
        unsafe {
            g.BindTexture(gles::TEXTURE_2D, tex);
            g.TexParameteri(gles::TEXTURE_2D, gles::TEXTURE_BASE_LEVEL, lvl);
            g.TexParameteri(gles::TEXTURE_2D, gles::TEXTURE_MAX_LEVEL, lvl);
        }
        sample_tex_to_fbo(g, fbo, prog, tex, &mut pixels);
        if check {
            check_pixel(&pixels, 8, 8, [rgb[0], rgb[1], rgb[2], 255], tag)?;
            *checksum = fnv1a64_extend(*checksum, &pixels);
        }
    }
    Ok(())
}

fn verify_astc_iter(
    g: &gles::Gles2,
    fbo: gles::types::GLuint,
    prog: gles::types::GLuint,
    tex: gles::types::GLuint,
    a: &CompressedAssets,
    check: bool,
    checksum: &mut u64,
) -> Result<(), String> {
    let mut pixels = [0u8; 16 * 16 * 4];
    // SAFETY: uploads 8x8 ASTC 4x4 texture and updates bottom-right 4x4 tile.
    unsafe {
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
        g.CompressedTexImage2D(
            gles::TEXTURE_2D,
            0,
            gles::COMPRESSED_RGBA_ASTC_4x4,
            8,
            8,
            0,
            64,
            a.astc_img.as_ptr().cast(),
        );
    }
    if check {
        check_gl(g, "astc_image")?;
    }
    // SAFETY: updates bottom-right 4x4 ASTC tile.
    unsafe {
        g.CompressedTexSubImage2D(
            gles::TEXTURE_2D,
            0,
            4,
            4,
            4,
            4,
            gles::COMPRESSED_RGBA_ASTC_4x4,
            16,
            a.astc_f.as_ptr().cast(),
        );
    }
    if check {
        check_gl(g, "astc_sub")?;
    }
    sample_tex_to_fbo(g, fbo, prog, tex, &mut pixels);
    if check {
        check_pixel(&pixels, 2, 2, [64, 192, 128, 255], "astc_base")?;
        check_pixel(&pixels, 14, 14, [224, 96, 160, 255], "astc_sub")?;
        *checksum = fnv1a64_extend(*checksum, &pixels);
    }
    Ok(())
}

fn run_inner(
    loaded_egl: &LoadedEgl,
    loaded_gles: &LoadedGles,
    env: &EglEnv,
    iters: u32,
) -> Result<(u64, u32, Vec<u64>), String> {
    if !env.es3 {
        return Err("compressed_textures requires GLES 3.0+".to_string());
    }
    let e = &loaded_egl.api;
    let g = &loaded_gles.api;
    let surf = env.create_pbuffer(loaded_egl, 16, 16)?;
    let ctx = env.create_context(loaded_egl, ptr::null())?;
    // SAFETY: `surf` and `ctx` are live handles on `env.dpy`.
    if unsafe { e.MakeCurrent(env.dpy, surf, surf, ctx) } == egl::FALSE {
        return Err("eglMakeCurrent failed".to_string());
    }

    let (fbo, fbo_tex) = create_rgba_fbo(loaded_gles, 16, 16)?;
    let prog = compile_program(loaded_gles, QUAD_VS, QUAD_FS)?;
    let astc_ok = has_astc_support(g);
    let assets = CompressedAssets::new();
    let (mut tex_etc2, mut tex_astc) = (0u32, 0u32);
    // SAFETY: allocates 2 textures in the current GLES3 context.
    unsafe {
        g.GenTextures(1, &raw mut tex_etc2);
        g.GenTextures(1, &raw mut tex_astc);
    }

    let mut gl_errors = 0u32;
    let mut checksum = FNV1A_INIT;
    let mut samples_ns = Vec::with_capacity(iters as usize);

    for i in 0..iters {
        let t0 = Instant::now();
        let last = i + 1 == iters;
        verify_etc2_iter(g, fbo, prog, tex_etc2, &assets, last, &mut checksum)?;
        if astc_ok {
            verify_astc_iter(g, fbo, prog, tex_astc, &assets, last, &mut checksum)?;
        }
        gl_errors += loaded_gles.drain_errors();
        samples_ns.push(t0.elapsed().as_nanos() as u64);
    }

    // SAFETY: releases all GLES and EGL handles created in this probe.
    unsafe {
        g.DeleteTextures(1, &raw const tex_etc2);
        g.DeleteTextures(1, &raw const tex_astc);
        g.DeleteTextures(1, &raw const fbo_tex);
        g.DeleteFramebuffers(1, &raw const fbo);
        g.DeleteProgram(prog);
        let _ = e.MakeCurrent(env.dpy, ptr::null(), ptr::null(), ptr::null());
        let _ = e.DestroyContext(env.dpy, ctx);
        let _ = e.DestroySurface(env.dpy, surf);
    }
    Ok((checksum, gl_errors, samples_ns))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etc2_solid_block_encodes_differential_zero_delta() {
        let (blk, rgb) = etc2_solid_block(24, 8, 4);
        assert_eq!(blk, [24 << 3, 8 << 3, 4 << 3, 0x02, 0, 0, 0, 0]);
        assert_eq!(rgb, [200, 68, 35]);
    }

    #[test]
    fn astc_solid_block_encodes_ldr_void_extent() {
        let blk = astc_solid_block(64, 192, 128, 255);
        assert_eq!(
            &blk[0..8],
            &[0xFC, 0xFD, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]
        );
        assert_eq!(&blk[8..16], &[64, 64, 192, 192, 128, 128, 255, 255]);
    }
}
