use gl_generator::{Api, Fallbacks, Profile, Registry, StructGenerator};
use std::{fs::File, io, path::Path};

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

fn generate_linux_drm_and_gbm(sysroot: &Path, mesa: &Path) {
    let manifest = rust_build_support::env_path("CARGO_MANIFEST_DIR");
    let drm_wrapper = manifest.join("include/drm_wrapper.h");
    let gbm_hdr = mesa.join("src/gbm/main/gbm.h");
    let mesa_inc = format!("-I{}", mesa.join("include").display());

    let target = std::env::var("TARGET").expect("TARGET");
    let multiarch = rust_build_support::linux_multiarch();

    let drm_builder = rust_build_support::linux_sysroot_bindgen(sysroot, &target, multiarch)
        .header(drm_wrapper.to_str().expect("UTF-8 drm_wrapper.h"))
        .clang_arg(&mesa_inc)
        .allowlist_type("drm_mode_modeinfo|drm_mode_card_res|drm_mode_get_connector|drm_mode_fb_cmd2|drm_mode_crtc|drm_mode_crtc_page_flip|drm_event_vblank")
        .allowlist_var("GFXBENCH_DRM_.*|DRM_MODE_PAGE_FLIP_EVENT|DRM_EVENT_FLIP_COMPLETE")
        .derive_default(true);
    rust_build_support::write_bindings(drm_builder, "drm_sys.rs", "gfxbench DRM");

    let gbm_builder = rust_build_support::linux_sysroot_bindgen(sysroot, &target, multiarch)
        .header(gbm_hdr.to_str().expect("UTF-8 gbm.h"))
    .clang_arg(&mesa_inc)
    .dynamic_library_name("GbmLib")
    .dynamic_link_require_all(true)
    .allowlist_function("gbm_create_device|gbm_device_destroy|gbm_bo_create|gbm_bo_destroy|gbm_bo_get_fd|gbm_bo_get_stride|gbm_bo_get_handle|gbm_bo_map|gbm_bo_unmap|gbm_surface_create|gbm_surface_destroy|gbm_surface_lock_front_buffer|gbm_surface_release_buffer")
    .allowlist_type("gbm_device|gbm_bo|gbm_surface|gbm_bo_handle|gbm_bo_flags|gbm_bo_transfer_flags");
    rust_build_support::write_bindings(gbm_builder, "gbm_sys.rs", "gfxbench GBM");

    println!("cargo:rerun-if-changed={}", drm_wrapper.display());
    println!("cargo:rerun-if-changed={}", gbm_hdr.display());
}

fn main() -> io::Result<()> {
    let out = rust_build_support::out_dir();
    generate_gl_apis(&out)?;
    if let (Some(sysroot), Some(mesa)) = (
        rust_build_support::opt_marker_dir("GFXBENCH_SYSROOT_MARKER"),
        rust_build_support::opt_marker_dir("GFXBENCH_MESA_MARKER"),
    ) {
        generate_linux_drm_and_gbm(&sysroot, &mesa);
    }
    println!("cargo:rerun-if-changed=build.rs");
    Ok(())
}
