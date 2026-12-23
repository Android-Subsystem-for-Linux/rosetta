use std::env;

fn main() {
    let zstd_include = rust_build_support::marker_dir("ZSTD_MARKER").join("lib");
    let builder = rust_build_support::android_ndk_bindgen("ZSTD_ANDROID_API")
        .clang_arg(format!("-I{}", zstd_include.display()))
        .default_enum_style(bindgen::EnumVariation::Consts)
        .prepend_enum_name(false)
        .header_contents(
            "zstd_wrapper.h",
            "#define ZSTD_STATIC_LINKING_ONLY\n\
             #include \"zstd.h\"\n\
             enum { ZSTD_PARAM_C_FORMAT = ZSTD_c_format, ZSTD_PARAM_D_FORMAT = ZSTD_d_format };\n",
        )
        .allowlist_function(
            "ZSTD_(createCCtx|freeCCtx|createDCtx|freeDCtx|createCDict|freeCDict\
            |createDDict|freeDDict|CCtx_reset|CCtx_setParameter|CCtx_refCDict\
            |compress2|compressBound|DCtx_reset|DCtx_setParameter|DCtx_refDDict\
            |decompressDCtx|decompressStream|DStreamInSize\
            |isError|getErrorName)",
        )
        .allowlist_type(
            "ZSTD_(CCtx|DCtx|CDict|DDict|cParameter|dParameter|format_e|ResetDirective\
            |inBuffer|outBuffer)",
        )
        .allowlist_var(
            "ZSTD_(c_compressionLevel|c_contentSizeFlag|c_checksumFlag|c_dictIDFlag\
            |d_windowLogMax|f_zstd1_magicless|reset_session_only|PARAM_C_FORMAT|PARAM_D_FORMAT)",
        );
    rust_build_support::write_bindings(builder, "zstd_sys.rs", "zstd");

    if env::var_os("CARGO_FEATURE_DICT_BUILDER").is_some() {
        let dict_builder = rust_build_support::android_ndk_bindgen("ZSTD_ANDROID_API")
            .clang_arg(format!("-I{}", zstd_include.display()))
            .header_contents("zdict_wrapper.h", "#include \"zdict.h\"\n")
            .allowlist_function("ZDICT_(trainFromBuffer|isError|getErrorName)");
        rust_build_support::write_bindings(dict_builder, "zdict_sys.rs", "zdict");
    } else {
        println!("cargo:rustc-link-lib=dylib=zstd");
    }
}
