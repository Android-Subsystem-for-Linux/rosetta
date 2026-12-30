//! Compiled GLES3 single-pass blitter shader programs (external-OES AHB, CPU NV12, CPU 32bpp RGBA)
//! and shared GLSL shader/program compilation helpers.

use std::ffi::{CString, c_int, c_uint};

use asl_ndk_compat::egl::{
    GL_COMPILE_STATUS, GL_FRAGMENT_SHADER, GL_LINK_STATUS, GL_TRIANGLES, GL_VERTEX_SHADER,
    glAttachShader, glBindVertexArray, glCompileShader, glCreateProgram, glCreateShader,
    glDeleteProgram, glDeleteShader, glDeleteVertexArrays, glDrawArrays, glGenVertexArrays,
    glGetProgramInfoLog, glGetProgramiv, glGetShaderInfoLog, glGetShaderiv, glGetUniformLocation,
    glLinkProgram, glShaderSource, glUniform1i,
};

// Fullscreen triangle generated from gl_VertexID so rendering needs no VBO or client arrays.
// When uFboYFlip != 0, NDC (-1, -1) maps to source (0, 0) so FBO row 0 matches top-down order.
const VERTEX_SHADER_SRC: &str = "\
#version 300 es
uniform mat4 uTexMatrix;
uniform int uFboYFlip;
out vec2 vTex;
void main() {
    float x = (gl_VertexID == 1) ? 3.0 : -1.0;
    float y = (gl_VertexID == 2) ? 3.0 : -1.0;
    vec2 quad = vec2((x + 1.0) * 0.5, (y + 1.0) * 0.5);
    float qy = (uFboYFlip != 0) ? quad.y : (1.0 - quad.y);
    gl_Position = vec4(x, y, 0.0, 1.0);
    vTex = (uTexMatrix * vec4(quad.x, qy, 0.0, 1.0)).xy;
}
";

const EXT_OES_FRAGMENT_SRC: &str = "\
#version 300 es
#extension GL_OES_EGL_image_external_essl3 : require
precision mediump float;
in vec2 vTex;
uniform samplerExternalOES uTex;
out vec4 fragColor;
void main() {
    fragColor = texture(uTex, vTex);
}
";

const NV12_FRAGMENT_SRC: &str = "\
#version 300 es
precision mediump float;
in vec2 vTex;
uniform sampler2D uTexY;
uniform sampler2D uTexUv;
uniform vec4 uYuvOffset;
uniform mat4 uYuvMatrix;
out vec4 fragColor;
void main() {
    float y = texture(uTexY, vTex).r;
    vec2 uv = texture(uTexUv, vTex).rg;
    vec3 yuv = vec3(y, uv.x, uv.y) - uYuvOffset.xyz;
    vec3 rgb = (uYuvMatrix * vec4(yuv, 1.0)).rgb;
    fragColor = vec4(clamp(rgb, 0.0, 1.0), 1.0);
}
";

const RGBA_FRAGMENT_SRC: &str = "\
#version 300 es
precision mediump float;
in vec2 vTex;
uniform sampler2D uTex;
uniform int uSwizzleMode;
out vec4 fragColor;
void main() {
    vec4 c = texture(uTex, vTex);
    if (uSwizzleMode == 1) {
        fragColor = vec4(c.r, c.g, c.b, 1.0);
    } else if (uSwizzleMode == 2) {
        fragColor = vec4(c.b, c.g, c.r, c.a);
    } else if (uSwizzleMode == 3) {
        fragColor = vec4(c.b, c.g, c.r, 1.0);
    } else if (uSwizzleMode == 4) {
        fragColor = vec4(c.g, c.b, c.a, c.r);
    } else if (uSwizzleMode == 5) {
        fragColor = vec4(c.g, c.b, c.a, 1.0);
    } else {
        fragColor = c;
    }
}
";

pub(super) struct ExtOesProgram {
    pub program: c_uint,
    pub u_tex_matrix: c_int,
    pub u_fbo_y_flip: c_int,
    pub u_tex: c_int,
}

pub(super) struct Nv12Program {
    pub program: c_uint,
    pub u_tex_matrix: c_int,
    pub u_fbo_y_flip: c_int,
    pub u_tex_y: c_int,
    pub u_tex_uv: c_int,
    pub u_yuv_offset: c_int,
    pub u_yuv_matrix: c_int,
}

pub(super) struct RgbaProgram {
    pub program: c_uint,
    pub u_tex_matrix: c_int,
    pub u_fbo_y_flip: c_int,
    pub u_tex: c_int,
    pub u_swizzle_mode: c_int,
}

pub(super) struct BlitShaders {
    pub empty_vao: c_uint,
    pub ext_oes: ExtOesProgram,
    pub nv12: Nv12Program,
    pub rgba: RgbaProgram,
}

impl BlitShaders {
    pub(super) fn compile() -> Result<Self, String> {
        let mut empty_vao: c_uint = 0;
        // SAFETY: EGL context is current on this thread.
        unsafe { glGenVertexArrays(1, &mut empty_vao) };
        if empty_vao == 0 {
            return Err("glGenVertexArrays failed for BlitShaders".to_owned());
        }
        let ext_oes = match compile_ext_oes() {
            Ok(p) => p,
            Err(err) => {
                // SAFETY: Context is current; cleaning up VAO on failure.
                unsafe { glDeleteVertexArrays(1, &empty_vao) };
                return Err(err);
            }
        };
        let nv12 = match compile_nv12() {
            Ok(p) => p,
            Err(err) => {
                // SAFETY: Context is current; cleaning up partially compiled program and VAO.
                unsafe {
                    glDeleteProgram(ext_oes.program);
                    glDeleteVertexArrays(1, &empty_vao);
                }
                return Err(err);
            }
        };
        let rgba = match compile_rgba() {
            Ok(p) => p,
            Err(err) => {
                // SAFETY: Context is current; cleaning up partially compiled programs and VAO.
                unsafe {
                    glDeleteProgram(ext_oes.program);
                    glDeleteProgram(nv12.program);
                    glDeleteVertexArrays(1, &empty_vao);
                }
                return Err(err);
            }
        };
        Ok(Self {
            empty_vao,
            ext_oes,
            nv12,
            rgba,
        })
    }

    pub(super) fn destroy(&self) {
        // SAFETY: Caller ensures EGL context is current before deleting shader programs and VAO.
        unsafe {
            glDeleteProgram(self.ext_oes.program);
            glDeleteProgram(self.nv12.program);
            glDeleteProgram(self.rgba.program);
            glDeleteVertexArrays(1, &self.empty_vao);
        }
    }
}

/// Draws a full-viewport triangle generated from `gl_VertexID` on an empty VAO.
///
/// # Safety
/// An ES 3.x EGL context must be current on this thread with a linked shader program bound whose
/// `uFboYFlip` uniform location matches `u_fbo_y_flip`, and `vao` must be a live VAO on it.
pub(super) unsafe fn draw_fullscreen_triangle(vao: c_uint, u_fbo_y_flip: c_int, fbo_y_flip: bool) {
    // SAFETY: Caller guarantees active GLES3 program, current context, and live VAO.
    unsafe {
        glUniform1i(u_fbo_y_flip, i32::from(fbo_y_flip));
        glBindVertexArray(vao);
        glDrawArrays(GL_TRIANGLES, 0, 3);
        glBindVertexArray(0);
    }
}

/// Compiles a GLSL shader object (`GL_VERTEX_SHADER` or `GL_FRAGMENT_SHADER`) on the current
/// GLES context, returning the shader handle or the compiler info log on error.
pub fn compile_shader(kind: c_uint, src: &str, label: &str) -> Result<c_uint, String> {
    let c_src = CString::new(src).map_err(|_| format!("{label} shader contains NUL"))?;
    let ptr = c_src.as_ptr();
    // SAFETY: Context is current; compiling GLSL source.
    let shader = unsafe { glCreateShader(kind) };
    if shader == 0 {
        return Err(format!("glCreateShader({label}) returned 0"));
    }
    // SAFETY: `ptr` points to a valid NUL-terminated string.
    unsafe {
        glShaderSource(shader, 1, &ptr, std::ptr::null());
        glCompileShader(shader);
    }
    let mut ok: c_int = 0;
    // SAFETY: Querying compile status on valid shader.
    unsafe { glGetShaderiv(shader, GL_COMPILE_STATUS, &mut ok) };
    if ok == 0 {
        let mut log = [0u8; 512];
        let mut len: c_int = 0;
        // SAFETY: Reading shader info log into stack buffer before deleting shader.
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
        return Err(format!("{label} shader compile failed: {msg}"));
    }
    Ok(shader)
}

/// Compiles and links a GLSL vertex + fragment shader pair on the current GLES context, cleaning
/// up intermediate shader objects automatically and returning the linked program handle.
pub fn compile_program(vert_src: &str, frag_src: &str, label: &str) -> Result<c_uint, String> {
    let vs = compile_shader(GL_VERTEX_SHADER, vert_src, label)?;
    let fs = match compile_shader(GL_FRAGMENT_SHADER, frag_src, label) {
        Ok(s) => s,
        Err(err) => {
            // SAFETY: Deleting vertex shader on fragment compile failure.
            unsafe { glDeleteShader(vs) };
            return Err(err);
        }
    };
    // SAFETY: Context is current; creating and linking shader program.
    let program = unsafe { glCreateProgram() };
    if program == 0 {
        // SAFETY: Deleting compiled shaders on program allocation failure.
        unsafe {
            glDeleteShader(vs);
            glDeleteShader(fs);
        }
        return Err(format!("glCreateProgram({label}) returned 0"));
    }
    // SAFETY: Attaching valid shaders and linking.
    unsafe {
        glAttachShader(program, vs);
        glAttachShader(program, fs);
        glLinkProgram(program);
        glDeleteShader(vs);
        glDeleteShader(fs);
    }
    let mut linked: c_int = 0;
    // SAFETY: Querying link status on live program.
    unsafe { glGetProgramiv(program, GL_LINK_STATUS, &mut linked) };
    if linked == 0 {
        let mut log = [0u8; 512];
        let mut len: c_int = 0;
        // SAFETY: Reading link info log and freeing program on error.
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
        return Err(format!("{label} program link failed: {msg}"));
    }
    Ok(program)
}

fn compile_ext_oes() -> Result<ExtOesProgram, String> {
    let (program, u_tex_matrix, u_fbo_y_flip) =
        link_blitter_program(EXT_OES_FRAGMENT_SRC, "ext_oes")?;
    // SAFETY: `program` is linked on the current context.
    let u_tex = unsafe { glGetUniformLocation(program, c"uTex".as_ptr()) };
    Ok(ExtOesProgram {
        program,
        u_tex_matrix,
        u_fbo_y_flip,
        u_tex,
    })
}

fn compile_nv12() -> Result<Nv12Program, String> {
    let (program, u_tex_matrix, u_fbo_y_flip) = link_blitter_program(NV12_FRAGMENT_SRC, "nv12")?;
    // SAFETY: `program` is linked on the current context.
    unsafe {
        Ok(Nv12Program {
            program,
            u_tex_matrix,
            u_fbo_y_flip,
            u_tex_y: glGetUniformLocation(program, c"uTexY".as_ptr()),
            u_tex_uv: glGetUniformLocation(program, c"uTexUv".as_ptr()),
            u_yuv_offset: glGetUniformLocation(program, c"uYuvOffset".as_ptr()),
            u_yuv_matrix: glGetUniformLocation(program, c"uYuvMatrix".as_ptr()),
        })
    }
}

fn compile_rgba() -> Result<RgbaProgram, String> {
    let (program, u_tex_matrix, u_fbo_y_flip) = link_blitter_program(RGBA_FRAGMENT_SRC, "rgba")?;
    // SAFETY: `program` is linked on the current context.
    unsafe {
        Ok(RgbaProgram {
            program,
            u_tex_matrix,
            u_fbo_y_flip,
            u_tex: glGetUniformLocation(program, c"uTex".as_ptr()),
            u_swizzle_mode: glGetUniformLocation(program, c"uSwizzleMode".as_ptr()),
        })
    }
}

fn link_blitter_program(frag_src: &str, label: &str) -> Result<(c_uint, c_int, c_int), String> {
    let program = compile_program(VERTEX_SHADER_SRC, frag_src, label)?;
    // SAFETY: Querying uniform locations on linked program.
    unsafe {
        let u_tex_matrix = glGetUniformLocation(program, c"uTexMatrix".as_ptr());
        let u_fbo_y_flip = glGetUniformLocation(program, c"uFboYFlip".as_ptr());
        if u_fbo_y_flip < 0 {
            glDeleteProgram(program);
            return Err(format!("{label} program missing uFboYFlip uniform"));
        }
        Ok((program, u_tex_matrix, u_fbo_y_flip))
    }
}
