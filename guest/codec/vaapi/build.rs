use std::env;

fn generate_sys_bindings() {
    let manifest = rust_build_support::env_path("CARGO_MANIFEST_DIR");
    let sysroot = rust_build_support::env_dir("ASL_GUEST_SYSROOT", "ASL_SYSROOT_MARKER");
    let target = env::var("TARGET").expect("TARGET");
    let multiarch = rust_build_support::linux_multiarch();
    let header = manifest.join("wrapper.h");
    let builder = rust_build_support::linux_sysroot_bindgen(&sysroot, &target, multiarch)
        .header(header.to_str().expect("UTF-8 header path"))
        .clang_arg("-D_GNU_SOURCE")
        .allowlist_type("VA.*|v4l2_.*|dma_buf_sync")
        .allowlist_var("VA_.*|V4L2_.*|DMA_BUF_.*|ASL_.*|H264_LAST_.*|HEVC_LAST_.*")
        .prepend_enum_name(false);
    rust_build_support::write_bindings(builder, "sys.rs", "asl-vaapi");
    println!("cargo:rerun-if-changed={}", header.display());
}

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return;
    }
    generate_sys_bindings();

    println!("cargo:rustc-cdylib-link-arg=-Wl,--disable-new-dtags");
    println!(
        "cargo:rustc-cdylib-link-arg=-Wl,-rpath,$ORIGIN:$ORIGIN/private:$ORIGIN/..:$ORIGIN/../private"
    );
    println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libasl.codec.vaapi.so");
    println!("cargo:rustc-cdylib-link-arg=-Wl,-z,defs");
    println!("cargo:rerun-if-changed=build.rs");
}
