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
             #include \"libyuv/planar_functions.h\"\n\
             #include \"libyuv/rotate.h\"\n\
             #include \"libyuv/scale.h\"\n",
        )
        .clang_arg(format!("-I{}", libyuv_include.display()))
        .default_enum_style(bindgen::EnumVariation::Consts)
        .prepend_enum_name(false)
        .allowlist_function(
            "ARGBToABGR|Android420ToI420|Android420ToI420Rotate|I420Copy|I420Mirror|I420Rotate|I420Scale|I420ToNV12|I420ToYUY2|MergeUVPlane|NV12Copy|NV12Mirror|NV12ToNV21",
        )
        .allowlist_type("RotationMode|FilterMode");
    rust_build_support::write_bindings(builder, "libyuv_sys.rs", "libyuv");
}
