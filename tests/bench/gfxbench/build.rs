use gl_generator::{Api, Fallbacks, Profile, Registry, StructGenerator};
use std::{
    env,
    fs::File,
    io,
    path::{Path, PathBuf},
};

fn env_dir(marker_env: &str) -> Option<PathBuf> {
    println!("cargo:rerun-if-env-changed={marker_env}");
    env::var_os(marker_env)
        .map(PathBuf::from)
        .and_then(|p| p.parent().map(PathBuf::from))
}

fn generate_gl_apis(out: &Path) -> io::Result<()> {
    let mut egl_file = File::create(out.join("egl_sys.rs"))?;
    Registry::new(
        Api::Egl,
        (1, 5),
        Profile::Core,
        Fallbacks::All,
        [
            "EGL_KHR_image_base",
            "EGL_KHR_gl_texture_2D_image",
            "EGL_KHR_fence_sync",
            "EGL_KHR_wait_sync",
            "EGL_EXT_image_dma_buf_import",
            "EGL_EXT_platform_base",
            "EGL_KHR_platform_gbm",
            "EGL_MESA_platform_gbm",
            "EGL_KHR_create_context",
            "EGL_KHR_create_context_no_error",
        ],
    )
    .write_bindings(StructGenerator, &mut egl_file)?;

    let mut gles_file = File::create(out.join("gles_sys.rs"))?;
    Registry::new(
        Api::Gles2,
        (3, 2),
        Profile::Core,
        Fallbacks::All,
        [
            "GL_OES_EGL_image",
            "GL_EXT_buffer_storage",
            "GL_KHR_no_error",
        ],
    )
    .write_bindings(StructGenerator, &mut gles_file)?;

    let mut gl_file = File::create(out.join("gl_sys.rs"))?;
    Registry::new(
        Api::Gl,
        (3, 3),
        Profile::Core,
        Fallbacks::All,
        ["GL_ARB_buffer_storage", "GL_KHR_no_error"],
    )
    .write_bindings(StructGenerator, &mut gl_file)?;

    Ok(())
}

fn generate_linux_drm_and_gbm(out: &Path, sysroot: &Path, mesa: &Path) -> io::Result<()> {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let drm_wrapper = manifest.join("include/drm_wrapper.h");
    let gbm_hdr = mesa.join("src/gbm/main/gbm.h");
    let clang_args = [
        "--target=aarch64-unknown-linux-gnu".to_owned(),
        format!("--sysroot={}", sysroot.display()),
        format!("-I{}", mesa.join("include").display()),
        format!(
            "-isystem{}",
            sysroot.join("usr/include/aarch64-linux-gnu").display()
        ),
        format!("-isystem{}", sysroot.join("usr/include").display()),
    ];

    bindgen::Builder::default()
        .header(drm_wrapper.to_str().expect("UTF-8 drm_wrapper.h"))
        .clang_args(&clang_args)
        .allowlist_type("drm_mode_modeinfo|drm_mode_card_res|drm_mode_get_connector|drm_mode_fb_cmd2|drm_mode_crtc|drm_mode_crtc_page_flip|drm_event_vblank")
        .allowlist_var("GFXBENCH_DRM_.*|DRM_MODE_PAGE_FLIP_EVENT|DRM_EVENT_FLIP_COMPLETE")
        .derive_default(true)
        .layout_tests(false)
        .generate_comments(false)
        .generate()
        .map_err(io::Error::other)?
        .write_to_file(out.join("drm_sys.rs"))?;

    bindgen::Builder::default()
        .header(gbm_hdr.to_str().expect("UTF-8 gbm.h"))
        .clang_args(&clang_args)
        .dynamic_library_name("GbmLib")
        .dynamic_link_require_all(true)
        .allowlist_function("gbm_create_device|gbm_device_destroy|gbm_bo_create|gbm_bo_destroy|gbm_bo_get_fd|gbm_bo_get_stride|gbm_bo_get_handle|gbm_bo_map|gbm_bo_unmap|gbm_surface_create|gbm_surface_destroy|gbm_surface_lock_front_buffer|gbm_surface_release_buffer")
        .allowlist_type("gbm_device|gbm_bo|gbm_surface|gbm_bo_handle|gbm_bo_flags|gbm_bo_transfer_flags")
        .layout_tests(false)
        .generate_comments(false)
        .generate()
        .map_err(io::Error::other)?
        .write_to_file(out.join("gbm_sys.rs"))?;

    println!("cargo:rerun-if-changed={}", drm_wrapper.display());
    println!("cargo:rerun-if-changed={}", gbm_hdr.display());
    Ok(())
}

fn main() -> io::Result<()> {
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    generate_gl_apis(&out)?;
    if let (Some(sysroot), Some(mesa)) = (
        env_dir("GFXBENCH_SYSROOT_MARKER"),
        env_dir("GFXBENCH_MESA_MARKER"),
    ) {
        generate_linux_drm_and_gbm(&out, &sysroot, &mesa)?;
    }
    println!("cargo:rerun-if-changed=build.rs");
    Ok(())
}
