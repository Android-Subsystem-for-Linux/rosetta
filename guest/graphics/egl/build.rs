use gl_generator::{Api, Fallbacks, Profile, Registry, generators};
use std::{
    env,
    fs::File,
    io::{self, Write},
    path::Path,
};

fn generate_egl_dispatch(out: &Path) -> io::Result<()> {
    let registry = Registry::new(
        Api::Egl,
        (1, 5),
        Profile::Core,
        Fallbacks::None,
        [
            "EGL_EXT_platform_base",
            "EGL_EXT_platform_wayland",
            "EGL_KHR_platform_wayland",
            "EGL_EXT_platform_device",
            "EGL_MESA_platform_gbm",
            "EGL_KHR_platform_gbm",
            "EGL_MESA_platform_surfaceless",
            "EGL_EXT_device_base",
            "EGL_EXT_device_query",
            "EGL_EXT_device_enumeration",
            "EGL_EXT_device_drm",
            "EGL_EXT_device_drm_render_node",
            "EGL_EXT_image_dma_buf_import",
            "EGL_EXT_image_dma_buf_import_modifiers",
            "EGL_KHR_swap_buffers_with_damage",
            "EGL_EXT_swap_buffers_with_damage",
            "EGL_EXT_buffer_age",
            "EGL_KHR_fence_sync",
            "EGL_KHR_wait_sync",
            "EGL_KHR_image",
            "EGL_KHR_image_base",
            "EGL_KHR_surfaceless_context",
            "EGL_KHR_no_config_context",
            "EGL_ANDROID_native_fence_sync",
            "EGL_ANDROID_image_native_buffer",
            "EGL_KHR_create_context",
            "EGL_KHR_create_context_no_error",
        ],
    );
    let mut f = File::create(out.join("egl_dispatch.rs"))?;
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
                | "BindAPI"
                | "QueryAPI"
                | "QueryContext"
                | "QuerySurface"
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
                | "GetCurrentSurface"
                | "ReleaseThread"
                | "CreateContext"
                | "DestroyContext"
                | "CreatePbufferSurface"
                | "CreatePbufferFromClientBuffer"
                | "CreateImage"
                | "CreateImageKHR"
                | "DestroyImage"
                | "DestroyImageKHR"
                | "CreateSync"
                | "CreateSyncKHR"
                | "DestroySync"
                | "DestroySyncKHR"
                | "ClientWaitSync"
                | "WaitSync"
                | "GetSyncAttrib"
                | "QueryDmaBufFormatsEXT"
                | "QueryDmaBufModifiersEXT"
                | "QueryDevicesEXT"
                | "QueryDeviceStringEXT"
                | "QueryDeviceAttribEXT"
                | "QueryDisplayAttribEXT"
        );
        writeln!(
            f,
            "#[unsafe(no_mangle)] pub unsafe extern \"system\" fn egl{n}({args})->{ret} {{"
        )?;
        if n != "GetError" {
            writeln!(f, "crate::backend::clear_error();")?;
        }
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
        } else if n == "DupNativeFenceFDANDROID" {
            "-1".to_owned()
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
    Ok(())
}

fn generate_cxx_bridge(out: &Path) -> io::Result<()> {
    let manifest = rust_build_support::env_path("CARGO_MANIFEST_DIR");
    let upstream = rust_build_support::env_dir("ASL_GFXSTREAM_SOURCE", "ASL_GFXSTREAM_MARKER");
    let mesa = rust_build_support::env_dir("ASL_MESA_SOURCE", "ASL_MESA_MARKER");
    let sysroot = rust_build_support::env_dir("ASL_GUEST_SYSROOT", "ASL_SYSROOT_MARKER");
    let includes = [
        manifest.join("include"),
        upstream.join("third_party/android/include"),
        upstream.join("third_party/opengl/include"),
        mesa.join("include"),
        mesa.join("src"),
        mesa.join("src/gfxstream/guest/platform/include"),
        mesa.join("src/gfxstream/guest/android"),
        mesa.join("src/gfxstream/guest/android/include"),
    ];
    let target = env::var("TARGET").expect("TARGET");
    let multiarch = rust_build_support::linux_multiarch();
    let header = manifest.join("include/window.hpp");
    let bridge = manifest.join("src/bridge.rs");
    // libc++ headers MUST precede C sysroot `-isystem` paths so `<cstdlib>` resolves libc++'s
    // `<stdlib.h>` wrapper before glibc's `<stdlib.h>`.
    let builder = bindgen::Builder::default()
        .header(header.to_str().expect("UTF-8 header path"))
        .clang_args([
            "-xc++".to_owned(),
            "-std=c++17".to_owned(),
            "-DANDROID".to_owned(),
            format!("--target={target}"),
            format!("--sysroot={}", sysroot.display()),
            "-nostdinc++".to_owned(),
            format!(
                "-isystem{}",
                sysroot.join("usr/lib/llvm-18/include/c++/v1").display()
            ),
            format!(
                "-isystem{}",
                sysroot.join("usr/include").join(multiarch).display()
            ),
            format!("-isystem{}", sysroot.join("usr/include").display()),
        ])
        .clang_args(includes.iter().map(|d| format!("-I{}", d.display())))
        .allowlist_type("VirtGpuCapset")
        .newtype_enum("VirtGpuCapset")
        .allowlist_var("PIPE_TEXTURE_2D|VIRGL_BIND_(RENDER_TARGET|LINEAR|SHARED)|ASL_.*")
        .layout_tests(false)
        .generate_comments(false);
    rust_build_support::write_bindings(builder, "formats.rs", "asl-egl formats");

    let mg_dispatch_hdr = rust_build_support::env_path("ASL_MOBILEGLUES_DISPATCH_HDR");
    let mg_builder = bindgen::Builder::default()
        .header(
            mg_dispatch_hdr
                .to_str()
                .expect("UTF-8 dispatch header path"),
        )
        .clang_args([
            format!("--target={target}"),
            format!("--sysroot={}", sysroot.display()),
            format!(
                "-isystem{}",
                sysroot.join("usr/include").join(multiarch).display()
            ),
            format!("-isystem{}", sysroot.join("usr/include").display()),
            format!(
                "-I{}",
                upstream.join("third_party/opengl/include").display()
            ),
        ])
        .allowlist_type("MgEglDispatch")
        .allowlist_var("MG_EGL_DISPATCH_ABI_VERSION")
        .layout_tests(false)
        .generate_comments(false);
    rust_build_support::write_bindings(
        mg_builder,
        "mg_egl_dispatch.rs",
        "asl-egl mobileglues dispatch",
    );
    println!("cargo:rerun-if-changed={}", mg_dispatch_hdr.display());

    let mut cxx = cxx_build::bridge(&bridge);
    cxx.includes(includes)
        .std("c++17")
        .cpp_link_stdlib("c++")
        .define("ANDROID", None);
    cxx.compile("asl-egl-cxx");
    // cxx-build populates OUT_DIR/cxxbridge with symlinks into the build-script sandbox,
    // which become dangling once Bazel exits the action. The compiled static archive is
    // already emitted in OUT_DIR; remove cxxbridge/ before returning.
    let _ = std::fs::remove_dir_all(out.join("cxxbridge"));

    println!("cargo:rerun-if-changed={}", header.display());
    println!("cargo:rerun-if-changed={}", bridge.display());
    Ok(())
}

fn main() -> io::Result<()> {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return Ok(());
    }
    let out = rust_build_support::out_dir();
    generate_egl_dispatch(&out)?;
    generate_cxx_bridge(&out)?;

    println!("cargo:rustc-cdylib-link-arg=-Wl,--disable-new-dtags");
    println!("cargo:rustc-cdylib-link-arg=-Wl,-rpath,$ORIGIN:$ORIGIN/private:$ORIGIN/..");
    println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libasl.graphics.egl.so");
    println!("cargo:rustc-cdylib-link-arg=-Wl,-z,defs");
    println!("cargo:rerun-if-changed=build.rs");
    Ok(())
}
