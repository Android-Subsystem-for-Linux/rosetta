use std::{env, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=ASL_GFXSTREAM_LIB_DIR");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android")
        && env::var_os("CARGO_FEATURE_ANDROID_GRAPHICS").is_some()
    {
        if let Some(lib_dir) = env::var_os("ASL_GFXSTREAM_LIB_DIR") {
            println!(
                "cargo:rustc-link-search=native={}",
                PathBuf::from(lib_dir).display()
            );
            println!("cargo:rustc-link-lib=dylib=gfxstream_backend");
        }
        println!("cargo:rustc-link-lib=dylib=android");
        println!("cargo:rustc-link-lib=dylib=mediandk");

        #[cfg(feature = "android-graphics")]
        generate_android_bindings();
    }
}

#[cfg(feature = "android-graphics")]
fn generate_android_bindings() {
    // 1. Internal C++ bridge header (bridge/android_window_bridge.h).
    let bridge_h = rust_build_support::env_path("ANDROID_WINDOW_BRIDGE_H");
    println!("cargo:rerun-if-changed={}", bridge_h.display());
    let bridge_builder = rust_build_support::android_ndk_bindgen("GRAPHICS_ANDROID_API")
        .header(bridge_h.to_str().expect("UTF-8 ANDROID_WINDOW_BRIDGE_H"))
        .allowlist_function("asl_gfxstream_.*")
        .allowlist_type("AslExternalAhb.*");
    rust_build_support::write_bindings(
        bridge_builder,
        "android_window_bridge_sys.rs",
        "android_window_bridge",
    );

    // 2. Upstream gfxstream stream_renderer C API headers.
    let gfxstream_include = rust_build_support::marker_dir("GFXSTREAM_MARKER").join("host/include");
    let sr_builder = rust_build_support::android_ndk_bindgen("GRAPHICS_ANDROID_API")
        .header_contents(
            "stream_renderer_wrapper.h",
            "#include \"gfxstream/virtio-gpu-gfxstream-renderer-unstable.h\"\n",
        )
        .clang_arg(format!("-I{}", gfxstream_include.display()))
        .raw_line("use libc::iovec;")
        .blocklist_type("iovec")
        .default_enum_style(bindgen::EnumVariation::Consts)
        .prepend_enum_name(false)
        .derive_default(true)
        .allowlist_function("stream_renderer_.*")
        .allowlist_type("stream_renderer_.*|RendererFlags")
        .allowlist_var("STREAM_RENDERER_.*|STREAM_HANDLE_TYPE_.*|STREAM_BLOB_.*");
    rust_build_support::write_bindings(
        sr_builder,
        "stream_renderer_sys.rs",
        "gfxstream stream_renderer",
    );
}
