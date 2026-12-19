fn main() {
    // GNU ld drops `--as-needed` shared libraries listed before the rlib that references them;
    // recording `-lyuv` in crate metadata makes rustc emit `-lyuv` after `libasl_libyuv.rlib`.
    println!("cargo:rustc-link-lib=dylib=yuv");
    let libyuv_include = rust_build_support::marker_dir("LIBYUV_MARKER").join("include");
    let builder = rust_build_support::android_ndk_bindgen("LIBYUV_ANDROID_API")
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
        );
    rust_build_support::write_bindings(builder, "libyuv_sys.rs", "libyuv");
}
