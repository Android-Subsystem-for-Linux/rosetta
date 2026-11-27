#[path = "codegen/registry.rs"]
mod registry;

use gl_generator::{Api, Fallbacks, Profile, Registry};
use std::{env, fs::File, io, path::PathBuf};

fn main() -> io::Result<()> {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return Ok(());
    }
    let egl = Registry::new(
        Api::Egl,
        (1, 5),
        Profile::Core,
        Fallbacks::None,
        [
            "EGL_KHR_create_context",
            "EGL_EXT_platform_base",
            "EGL_KHR_platform_x11",
            "EGL_KHR_surfaceless_context",
            "EGL_KHR_swap_buffers_with_damage",
            "EGL_EXT_swap_buffers_with_damage",
            "EGL_KHR_gl_colorspace",
            "EGL_KHR_fence_sync",
            "EGL_KHR_wait_sync",
        ],
    );
    registry::egl(&mut File::create(out.join("egl.rs"))?, &egl)?;
    let glx = Registry::new(
        Api::Glx,
        (1, 4),
        Profile::Core,
        Fallbacks::None,
        [
            "GLX_ARB_get_proc_address",
            "GLX_ARB_create_context",
            "GLX_ARB_create_context_profile",
            "GLX_ARB_multisample",
            "GLX_EXT_swap_control",
            "GLX_EXT_visual_info",
            "GLX_EXT_visual_rating",
        ],
    );
    registry::glx(&mut File::create(out.join("glx.rs"))?, &glx)?;
    bindgen::Builder::default()
        .header_contents(
            "mgl-x11-abi.h",
            "#include <X11/Xlibint.h>\n#include <GL/glxproto.h>\n#include <xcb/xcb.h>",
        )
        .allowlist_var("X_Error|X_GLX.*|GLXBad.*|Bad(Access|Match|Value|Alloc|Pixmap|Window|Font)")
        .allowlist_function("_XError|xcb_generate_id")
        .opaque_type("_XDisplay")
        .blocklist_type("xcb_connection_t")
        .raw_line("use x11_dl::xlib_xcb::xcb_connection_t;")
        .layout_tests(false)
        .generate_comments(false)
        .generate()
        .map_err(io::Error::other)?
        .write_to_file(out.join("x11_abi.rs"))?;
    println!("cargo:rerun-if-changed=codegen");
    println!("cargo:rerun-if-changed=build.rs");
    Ok(())
}
