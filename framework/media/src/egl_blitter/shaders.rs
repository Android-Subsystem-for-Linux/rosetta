//! Compiled GLES3 single-pass blitter shader programs (external-OES AHB, CPU NV12, CPU 32bpp RGBA).

use std::ffi::{CString, c_int, c_uint};

use asl_ndk_compat::egl::{
    GL_COMPILE_STATUS, GL_FLOAT, GL_FRAGMENT_SHADER, GL_LINK_STATUS, GL_TRIANGLE_STRIP,
    GL_VERTEX_SHADER, glAttachShader, glCompileShader, glCreateProgram, glCreateShader,
    glDeleteProgram, glDeleteShader, glDisableVertexAttribArray, glDrawArrays,
    glEnableVertexAttribArray, glGetAttribLocation, glGetProgramInfoLog, glGetProgramiv,
    glGetShaderInfoLog, glGetShaderiv, glGetUniformLocation, glLinkProgram, glShaderSource,
    glVertexAttribPointer,
};

const VERTEX_SHADER_SRC: &str = "\
attribute vec2 aPos;
attribute vec2 aTex;
uniform mat4 uTexMatrix;
varying vec2 vTex;
void main() {
    gl_Position = vec4(aPos, 0.0, 1.0);
    vTex = (uTexMatrix * vec4(aTex, 0.0, 1.0)).xy;
}
";

const EXT_OES_FRAGMENT_SRC: &str = "\
#extension GL_OES_EGL_image_external : require
precision mediump float;
varying vec2 vTex;
uniform samplerExternalOES uTex;
void main() {
    gl_FragColor = texture2D(uTex, vTex);
}
";

const NV12_FRAGMENT_SRC: &str = "\
precision mediump float;
varying vec2 vTex;
uniform sampler2D uTexY;
uniform sampler2D uTexUv;
uniform vec4 uYuvOffset;
uniform mat4 uYuvMatrix;
void main() {
    float y = texture2D(uTexY, vTex).r;
    vec2 uv = texture2D(uTexUv, vTex).rg;
    vec3 yuv = vec3(y, uv.x, uv.y) - uYuvOffset.xyz;
    vec3 rgb = (uYuvMatrix * vec4(yuv, 1.0)).rgb;
    gl_FragColor = vec4(clamp(rgb, 0.0, 1.0), 1.0);
}
";

const RGBA_FRAGMENT_SRC: &str = "\
precision mediump float;
varying vec2 vTex;
uniform sampler2D uTex;
uniform int uSwizzleMode;
void main() {
    vec4 c = texture2D(uTex, vTex);
    if (uSwizzleMode == 1) {
        gl_FragColor = vec4(c.r, c.g, c.b, 1.0);
    } else if (uSwizzleMode == 2) {
        gl_FragColor = vec4(c.b, c.g, c.r, c.a);
    } else if (uSwizzleMode == 3) {
        gl_FragColor = vec4(c.b, c.g, c.r, 1.0);
    } else if (uSwizzleMode == 4) {
        gl_FragColor = vec4(c.g, c.b, c.a, c.r);
    } else if (uSwizzleMode == 5) {
        gl_FragColor = vec4(c.g, c.b, c.a, 1.0);
    } else {
        gl_FragColor = c;
    }
}
";

pub(super) struct ExtOesProgram {
    pub program: c_uint,
    pub a_pos: c_uint,
    pub a_tex: c_uint,
    pub u_tex_matrix: c_int,
    pub u_tex: c_int,
}

pub(super) struct Nv12Program {
    pub program: c_uint,
    pub a_pos: c_uint,
    pub a_tex: c_uint,
    pub u_tex_matrix: c_int,
    pub u_tex_y: c_int,
    pub u_tex_uv: c_int,
    pub u_yuv_offset: c_int,
    pub u_yuv_matrix: c_int,
}

pub(super) struct RgbaProgram {
    pub program: c_uint,
    pub a_pos: c_uint,
    pub a_tex: c_uint,
    pub u_tex_matrix: c_int,
    pub u_tex: c_int,
    pub u_swizzle_mode: c_int,
}

pub(super) struct BlitShaders {
    pub ext_oes: ExtOesProgram,
    pub nv12: Nv12Program,
    pub rgba: RgbaProgram,
}

impl BlitShaders {
    pub(super) fn compile() -> Result<Self, String> {
        let ext_oes = compile_ext_oes()?;
        let nv12 = match compile_nv12() {
            Ok(p) => p,
            Err(err) => {
                // SAFETY: Context is current; cleaning up partially compiled program.
                unsafe { glDeleteProgram(ext_oes.program) };
                return Err(err);
            }
        };
        let rgba = match compile_rgba() {
            Ok(p) => p,
            Err(err) => {
                // SAFETY: Context is current; cleaning up partially compiled programs.
                unsafe {
                    glDeleteProgram(ext_oes.program);
                    glDeleteProgram(nv12.program);
                }
                return Err(err);
            }
        };
        Ok(Self {
            ext_oes,
            nv12,
            rgba,
        })
    }

    pub(super) fn destroy(&self) {
        // SAFETY: Caller ensures EGL context is current before deleting shader programs.
        unsafe {
            glDeleteProgram(self.ext_oes.program);
            glDeleteProgram(self.nv12.program);
            glDeleteProgram(self.rgba.program);
        }
    }
}

/// Draws a full-viewport quad using client-side interleaved `[x, y, qx, qy]` vertices.
/// When `fbo_y_flip` is `true`, destination top-left `(0, 0)` maps to NDC `(-1, -1)` so row 0 of
/// an FBO-backed AHB matches top-down memory order.
///
/// # Safety
/// An ES 3.x EGL context must be current on this thread with a linked shader program bound whose
/// position and texture attribute locations match `a_pos` and `a_tex`.
pub(super) unsafe fn draw_fullscreen_quad(a_pos: c_uint, a_tex: c_uint, fbo_y_flip: bool) {
    let verts: [f32; 16] = if fbo_y_flip {
        [
            -1.0, -1.0, 0.0, 0.0, // top-left -> FBO row 0
            1.0, -1.0, 1.0, 0.0, // top-right
            -1.0, 1.0, 0.0, 1.0, // bottom-left
            1.0, 1.0, 1.0, 1.0, // bottom-right
        ]
    } else {
        [
            -1.0, 1.0, 0.0, 0.0, // top-left -> EGLSurface top
            1.0, 1.0, 1.0, 0.0, // top-right
            -1.0, -1.0, 0.0, 1.0, // bottom-left
            1.0, -1.0, 1.0, 1.0, // bottom-right
        ]
    };
    let stride = (4 * std::mem::size_of::<f32>()) as c_int;
    // SAFETY: Caller guarantees active shader program and current context; `verts` outlives draw.
    unsafe {
        glEnableVertexAttribArray(a_pos);
        glEnableVertexAttribArray(a_tex);
        glVertexAttribPointer(a_pos, 2, GL_FLOAT, 0, stride, verts.as_ptr().cast());
        glVertexAttribPointer(a_tex, 2, GL_FLOAT, 0, stride, verts.as_ptr().add(2).cast());
        glDrawArrays(GL_TRIANGLE_STRIP, 0, 4);
        glDisableVertexAttribArray(a_pos);
        glDisableVertexAttribArray(a_tex);
    }
}

fn compile_ext_oes() -> Result<ExtOesProgram, String> {
    let (program, a_pos, a_tex, u_tex_matrix) = link_program(EXT_OES_FRAGMENT_SRC, "ext_oes")?;
    // SAFETY: `program` is linked on the current context.
    let u_tex = unsafe { glGetUniformLocation(program, c"uTex".as_ptr()) };
    Ok(ExtOesProgram {
        program,
        a_pos,
        a_tex,
        u_tex_matrix,
        u_tex,
    })
}

fn compile_nv12() -> Result<Nv12Program, String> {
    let (program, a_pos, a_tex, u_tex_matrix) = link_program(NV12_FRAGMENT_SRC, "nv12")?;
    // SAFETY: `program` is linked on the current context.
    unsafe {
        Ok(Nv12Program {
            program,
            a_pos,
            a_tex,
            u_tex_matrix,
            u_tex_y: glGetUniformLocation(program, c"uTexY".as_ptr()),
            u_tex_uv: glGetUniformLocation(program, c"uTexUv".as_ptr()),
            u_yuv_offset: glGetUniformLocation(program, c"uYuvOffset".as_ptr()),
            u_yuv_matrix: glGetUniformLocation(program, c"uYuvMatrix".as_ptr()),
        })
    }
}

fn compile_rgba() -> Result<RgbaProgram, String> {
    let (program, a_pos, a_tex, u_tex_matrix) = link_program(RGBA_FRAGMENT_SRC, "rgba")?;
    // SAFETY: `program` is linked on the current context.
    unsafe {
        Ok(RgbaProgram {
            program,
            a_pos,
            a_tex,
            u_tex_matrix,
            u_tex: glGetUniformLocation(program, c"uTex".as_ptr()),
            u_swizzle_mode: glGetUniformLocation(program, c"uSwizzleMode".as_ptr()),
        })
    }
}

fn compile_shader(kind: c_uint, src: &str, label: &str) -> Result<c_uint, String> {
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

fn link_program(frag_src: &str, label: &str) -> Result<(c_uint, c_uint, c_uint, c_int), String> {
    let vs = compile_shader(GL_VERTEX_SHADER, VERTEX_SHADER_SRC, label)?;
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
    // SAFETY: Querying attribute and uniform locations on linked program.
    unsafe {
        let a_pos = glGetAttribLocation(program, c"aPos".as_ptr());
        let a_tex = glGetAttribLocation(program, c"aTex".as_ptr());
        let u_tex_matrix = glGetUniformLocation(program, c"uTexMatrix".as_ptr());
        if a_pos < 0 || a_tex < 0 {
            glDeleteProgram(program);
            return Err(format!("{label} program missing aPos/aTex attributes"));
        }
        Ok((program, a_pos as c_uint, a_tex as c_uint, u_tex_matrix))
    }
}
