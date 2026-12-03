use gl_generator::{Api, Fallbacks, Profile, Registry, generators};
use std::{
    env,
    fs::File,
    io::{self, Write},
    path::PathBuf,
};

fn main() -> io::Result<()> {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return Ok(());
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let registry = Registry::new(
        Api::Egl,
        (1, 5),
        Profile::Core,
        Fallbacks::None,
        [
            "EGL_EXT_platform_base",
            "EGL_EXT_platform_wayland",
            "EGL_KHR_platform_wayland",
            "EGL_KHR_swap_buffers_with_damage",
            "EGL_EXT_swap_buffers_with_damage",
            "EGL_KHR_fence_sync",
            "EGL_KHR_wait_sync",
            "EGL_KHR_image_base",
            "EGL_ANDROID_native_fence_sync",
            "EGL_KHR_create_context",
        ],
    );
    let mut f = File::create(out.join("platform.rs"))?;
    writeln!(
        f,
        "mod __gl_imports {{ pub use std::os::raw; }} pub mod types {{"
    )?;
    generators::gen_types(Api::Egl, &mut f)?;
    writeln!(f, "}}")?;
    for e in &registry.enums {
        generators::gen_enum_item(e, "types::", &mut f)?;
    }
    let mut fields = String::new();
    let mut init = String::new();
    let mut names = String::new();
    for cmd in &registry.cmds {
        let n = &cmd.proto.ident;
        let args = generators::gen_parameters(cmd, true, true).join(", ");
        let pass = generators::gen_parameters(cmd, true, false);
        let ret = &cmd.proto.ty;
        let sig = format!("unsafe extern \"system\" fn({args})->{ret}");
        fields.push_str(&format!("pub {n}: Option<{sig}>,"));
        init.push_str(&format!("{n}: get(c\"egl{n}\").map(|p| unsafe {{ std::mem::transmute::<*mut std::ffi::c_void, {sig}>(p) }}),"));
        names.push_str(&format!("b\"egl{n}\" => egl{n} as *mut std::ffi::c_void,"));
        let custom = matches!(
            n.as_str(),
            "GetDisplay"
                | "GetPlatformDisplay"
                | "GetPlatformDisplayEXT"
                | "GetProcAddress"
                | "GetError"
                | "QueryString"
                | "Initialize"
                | "Terminate"
                | "GetConfigAttrib"
                | "ChooseConfig"
                | "CreateWindowSurface"
                | "CreatePlatformWindowSurface"
                | "CreatePlatformWindowSurfaceEXT"
                | "CreatePixmapSurface"
                | "CreatePlatformPixmapSurface"
                | "CreatePlatformPixmapSurfaceEXT"
                | "DestroySurface"
                | "SwapBuffers"
                | "SwapBuffersWithDamageEXT"
                | "SwapBuffersWithDamageKHR"
                | "SwapInterval"
                | "MakeCurrent"
                | "GetCurrentDisplay"
                | "ReleaseThread"
                | "CreateContext"
                | "DestroyContext"
                | "CreatePbufferSurface"
                | "CreatePbufferFromClientBuffer"
        );
        writeln!(
            f,
            "#[unsafe(no_mangle)] pub unsafe extern \"system\" fn egl{n}({args})->{ret} {{"
        )?;
        if custom {
            writeln!(
                f,
                "unsafe {{ crate::platform::{n}({}) }} }}",
                pass.join(", ")
            )?;
            continue;
        }
        let fail = if ret == "()" {
            "()".to_owned()
        } else {
            "unsafe { std::mem::zeroed() }".to_owned()
        };
        let mut mapped = pass;
        if let Some((i, _)) = cmd
            .params
            .iter()
            .enumerate()
            .find(|(_, p)| p.ty == "types::EGLDisplay")
        {
            let ctx = cmd
                .params
                .iter()
                .find(|p| p.ty == "types::EGLContext")
                .map_or("std::ptr::null()", |p| p.ident.as_str());
            let surfaces = cmd
                .params
                .iter()
                .filter(|p| p.ty == "types::EGLSurface")
                .map(|p| p.ident.as_str())
                .collect::<Vec<_>>()
                .join(",");
            writeln!(
                f,
                "let Some(native_display) = crate::display::target({}, {ctx}, &[{surfaces}]) else {{ return {fail}; }};",
                mapped[i]
            )?;
            mapped[i] = "native_display".into();
        }
        writeln!(
            f,
            "let Some(call) = crate::backend::get().and_then(|b| b.f.{n}) else {{ crate::backend::error(BAD_PARAMETER); return {fail}; }}; unsafe {{call({})}} }}",
            mapped.join(", ")
        )?;
    }
    writeln!(
        f,
        "pub struct Functions {{ {fields} }} impl Functions {{ pub fn load(mut get: impl FnMut(&std::ffi::CStr)->Option<*mut std::ffi::c_void>) -> Self {{ Self {{ {init} }} }} }}"
    )?;
    writeln!(
        f,
        "pub fn exported(n: &[u8])->*mut std::ffi::c_void {{ match n {{ {names} _=>std::ptr::null_mut() }} }}"
    )?;
    println!("cargo:rustc-cdylib-link-arg=-Wl,--disable-new-dtags");
    println!("cargo:rustc-cdylib-link-arg=-Wl,-rpath,$ORIGIN:$ORIGIN/..");
    println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libwinsys-platform.so");
    println!("cargo:rerun-if-changed=../gfxstream/api.rs");
    println!("cargo:rerun-if-changed=build.rs");
    Ok(())
}
