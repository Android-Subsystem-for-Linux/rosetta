#[cfg(feature = "linux-uapi")]
fn main() {
    use std::env;
    use std::path::PathBuf;

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return;
    }
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let sysroot = rust_build_support::env_dir("ASL_GUEST_SYSROOT", "ASL_SYSROOT_MARKER");
    let mesa = rust_build_support::env_dir("ASL_MESA_SOURCE", "ASL_MESA_MARKER");
    let target = env::var("TARGET").expect("TARGET");
    let multiarch = rust_build_support::linux_multiarch();
    let header = manifest.join("wrapper.h");
    println!("cargo:rerun-if-changed={}", header.display());

    let builder = rust_build_support::linux_sysroot_bindgen(&sysroot, &target, multiarch)
        .header(header.to_str().expect("UTF-8 wrapper.h"))
        .clang_arg(format!("-I{}", mesa.join("include").display()))
        .derive_default(true)
        .allowlist_type(
            "drm_version|drm_gem_close|drm_prime_handle\
             |drm_syncobj_(create|destroy|handle|transfer|timeline_array|timeline_wait)\
             |drm_virtgpu_(resource_create|resource_info|map|3d_box|3d_transfer_to_host|3d_wait)\
             |dma_buf_(sync|import_sync_file)",
        )
        .allowlist_var(
            "ASL_(DRM|DMA_BUF)_IOCTL_.*\
             |DRM_(CLOEXEC|RDWR)\
             |DRM_SYNCOBJ_.*\
             |DMA_BUF_SYNC_.*",
        );
    rust_build_support::write_bindings(builder, "drm_uapi_sys.rs", "Linux DRM/virtgpu/dma-buf");
}

#[cfg(not(feature = "linux-uapi"))]
fn main() {}
