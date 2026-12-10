use std::{env, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=ROSETTA_GFXSTREAM_LIB_DIR");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android")
        && env::var_os("CARGO_FEATURE_ANDROID_DISPLAY").is_some()
    {
        if let Some(lib_dir) = env::var_os("ROSETTA_GFXSTREAM_LIB_DIR") {
            println!(
                "cargo:rustc-link-search=native={}",
                PathBuf::from(lib_dir).display()
            );
            println!("cargo:rustc-link-lib=dylib=gfxstream_backend");
        }
        println!("cargo:rustc-link-lib=dylib=android");
        println!("cargo:rustc-link-lib=dylib=EGL");
        println!("cargo:rustc-link-lib=dylib=GLESv2");
        println!("cargo:rustc-link-lib=dylib=mediandk");

        #[cfg(feature = "android-display")]
        generate_surface_control_bindings();
    }
}

/// ndk-sys 0.6 does not cover `surface_control.h`; generate only the API 29 entry points used here.
#[cfg(feature = "android-display")]
fn generate_surface_control_bindings() {
    let path = |key: &str| {
        println!("cargo:rerun-if-env-changed={key}");
        PathBuf::from(
            env::var_os(key)
                .unwrap_or_else(|| panic!("missing {key} from the Android Bazel build")),
        )
    };
    let clang = path("CLANG_PATH");
    let android_api = env::var("DISPLAY_ANDROID_API").expect("missing DISPLAY_ANDROID_API");
    println!("cargo:rerun-if-env-changed=DISPLAY_ANDROID_API");
    let sysroot = clang
        .parent()
        .and_then(|bin| bin.parent())
        .map(|prebuilt| prebuilt.join("sysroot"))
        .unwrap_or_else(|| panic!("invalid CLANG_PATH: {}", clang.display()));
    let out_dir = path("OUT_DIR");

    bindgen::Builder::default()
        .header_contents(
            "surface_control_wrapper.h",
            "#include <android/api-level.h>\n#include <android/surface_control.h>\n",
        )
        .clang_arg(format!("--target=aarch64-linux-android{android_api}"))
        .clang_arg(format!("--sysroot={}", sysroot.display()))
        .raw_line("use ndk_sys::{AHardwareBuffer, ANativeWindow, ARect};")
        .blocklist_type("(AHardwareBuffer|ANativeWindow|ARect)")
        .default_enum_style(bindgen::EnumVariation::Consts)
        .prepend_enum_name(false)
        .allowlist_function(
            "android_get_device_api_level\
            |ASurfaceControl_(create|createFromWindow|release)\
            |ASurfaceTransaction_(create|delete|apply|setOnComplete|reparent|setVisibility|setZOrder|setBuffer|setColor|setGeometry|setBufferTransparency|setBufferAlpha|setBufferDataSpace|setDamageRegion|setHdrMetadata_smpte2086|setHdrMetadata_cta861_3)\
            |ASurfaceTransactionStats_(getLatchTime|getPresentFenceFd|getASurfaceControls|releaseASurfaceControls|getPreviousReleaseFenceFd)",
        )
        .allowlist_type("ASurface.*")
        .allowlist_var("ASURFACE_TRANSACTION_.*")
        .layout_tests(false)
        .generate_comments(false)
        .generate()
        .expect("generate Android ASurfaceControl bindings")
        .write_to_file(out_dir.join("surface_control_sys.rs"))
        .expect("write OUT_DIR/surface_control_sys.rs");
}
