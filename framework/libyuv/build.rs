use std::{env, path::PathBuf};

fn env_path(key: &str) -> PathBuf {
    println!("cargo:rerun-if-env-changed={key}");
    PathBuf::from(env::var_os(key).unwrap_or_else(|| panic!("missing {key} from the Bazel build")))
}

fn ndk_target_and_sysroot() -> (String, String) {
    let clang = env_path("CLANG_PATH");
    let android_api = env::var("LIBYUV_ANDROID_API").expect("missing LIBYUV_ANDROID_API");
    println!("cargo:rerun-if-env-changed=LIBYUV_ANDROID_API");
    let sysroot = clang
        .parent()
        .and_then(|bin| bin.parent())
        .map(|prebuilt| prebuilt.join("sysroot"))
        .unwrap_or_else(|| panic!("invalid CLANG_PATH: {}", clang.display()));
    (
        format!("--target=aarch64-linux-android{android_api}"),
        format!("--sysroot={}", sysroot.display()),
    )
}

fn main() {
    // GNU ld drops `--as-needed` shared libraries listed before the rlib that references them;
    // recording `-lyuv` in crate metadata makes rustc emit `-lyuv` after `libasl_libyuv.rlib`.
    println!("cargo:rustc-link-lib=dylib=yuv");
    let (target_arg, sysroot_arg) = ndk_target_and_sysroot();
    let out_dir = env_path("OUT_DIR");
    let libyuv_marker = env_path("LIBYUV_MARKER");
    let libyuv_include = libyuv_marker
        .parent()
        .expect("LIBYUV_MARKER parent")
        .join("include");
    bindgen::Builder::default()
        .clang_arg(&target_arg)
        .clang_arg(&sysroot_arg)
        .layout_tests(false)
        .generate_comments(false)
        .header_contents(
            "libyuv_wrapper.h",
            "#include \"libyuv/convert.h\"\n\
             #include \"libyuv/convert_from.h\"\n\
             #include \"libyuv/convert_from_argb.h\"\n\
             #include \"libyuv/planar_functions.h\"\n",
        )
        .clang_arg(format!("-I{}", libyuv_include.display()))
        .allowlist_function(
            "ARGBToABGR|Android420ToI420|I420ToNV12|MergeUVPlane|NV12Copy|NV12ToNV21",
        )
        .generate()
        .expect("generate libyuv bindings")
        .write_to_file(out_dir.join("libyuv_sys.rs"))
        .expect("write OUT_DIR/libyuv_sys.rs");
}
