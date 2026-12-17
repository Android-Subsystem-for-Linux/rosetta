use gl_generator::{Api, Fallbacks, Profile, Registry, generators};
use std::{
    env,
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
};

fn generate_gles_dispatch(out: &Path) -> io::Result<()> {
    let registry = Registry::new(
        Api::Gles2,
        (3, 2),
        Profile::Core,
        Fallbacks::None,
        [
            "GL_OES_EGL_image",
            "GL_OES_vertex_array_object",
            "GL_OES_mapbuffer",
            "GL_OES_get_program_binary",
            "GL_OES_texture_3D",
            "GL_OES_texture_buffer",
            "GL_EXT_texture_buffer",
            "GL_EXT_draw_buffers_indexed",
            "GL_EXT_discard_framebuffer",
            "GL_EXT_robustness",
            "GL_EXT_multi_draw_arrays",
            "GL_EXT_multi_draw_indirect",
            "GL_OES_draw_elements_base_vertex",
            "GL_EXT_draw_elements_base_vertex",
            "GL_OES_sample_shading",
            "GL_EXT_copy_image",
            "GL_EXT_clip_control",
            "GL_EXT_blend_func_extended",
            "GL_EXT_disjoint_timer_query",
            "GL_EXT_buffer_storage",
            "GL_NV_polygon_mode",
            "GL_KHR_debug",
        ],
    );
    let mut f = File::create(out.join("gles_dispatch.rs"))?;
    writeln!(
        f,
        "mod __gl_imports {{ pub use std::os::raw; }} pub mod types {{"
    )?;
    generators::gen_types(Api::Gles2, &mut f)?;
    writeln!(f, "}}")?;
    for e in &registry.enums {
        if matches!(
            e.ident.as_str(),
            "VERSION" | "EXTENSIONS" | "NUM_EXTENSIONS"
        ) {
            generators::gen_enum_item(e, "types::", &mut f)?;
        }
    }
    let mut fields = String::new();
    let mut init = String::new();
    for cmd in &registry.cmds {
        let n = &cmd.proto.ident;
        let args = generators::gen_parameters(cmd, true, true).join(", ");
        let pass = generators::gen_parameters(cmd, true, false);
        let ret = &cmd.proto.ty;
        let sig = format!("unsafe extern \"system\" fn({args})->{ret}");
        fields.push_str(&format!("pub {n}: Option<{sig}>,"));
        let lookup = if n == "GetBufferPointervOES" {
            "get(c\"glGetBufferPointervOES\").or_else(|| get(c\"glGetBufferPointerv\"))".to_owned()
        } else {
            format!("get(c\"gl{n}\")")
        };
        init.push_str(&format!(
            "{n}: {lookup}.map(|p| unsafe {{ std::mem::transmute::<*mut std::ffi::c_void, {sig}>(p) }}),"
        ));
        let custom = matches!(n.as_str(), "GetString" | "GetStringi" | "GetIntegerv");
        writeln!(
            f,
            "#[cfg(target_os = \"linux\")] #[unsafe(no_mangle)] pub unsafe extern \"system\" fn gl{n}({args})->{ret} {{"
        )?;
        if custom {
            writeln!(
                f,
                "unsafe {{ crate::override_{n}({}) }} }}",
                pass.join(", ")
            )?;
            continue;
        }
        let fail = if ret == "()" {
            "()".to_owned()
        } else {
            "unsafe { std::mem::zeroed() }".to_owned()
        };
        writeln!(
            f,
            "let Some(call) = crate::backend().and_then(|b| b.f.{n}) else {{ return {fail}; }}; unsafe {{ call({}) }} }}",
            pass.join(", ")
        )?;
    }
    writeln!(
        f,
        "pub struct Functions {{ {fields} }} impl Functions {{ pub fn load(mut get: impl FnMut(&std::ffi::CStr)->Option<*mut std::ffi::c_void>) -> Self {{ Self {{ {init} }} }} }}"
    )?;
    Ok(())
}

fn main() -> io::Result<()> {
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    generate_gles_dispatch(&out)?;
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-cdylib-link-arg=-Wl,--disable-new-dtags");
        println!("cargo:rustc-cdylib-link-arg=-Wl,-rpath,$ORIGIN:$ORIGIN/private:$ORIGIN/..");
        println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libGLESv2.so.2");
        println!("cargo:rustc-cdylib-link-arg=-Wl,-z,defs");
    }
    println!("cargo:rerun-if-changed=build.rs");
    Ok(())
}
