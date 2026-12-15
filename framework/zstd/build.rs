use std::{env, path::PathBuf};

fn env_path(key: &str) -> PathBuf {
    println!("cargo:rerun-if-env-changed={key}");
    PathBuf::from(env::var_os(key).unwrap_or_else(|| panic!("missing {key} from the Bazel build")))
}

fn ndk_target_and_sysroot() -> (String, String) {
    let clang = env_path("CLANG_PATH");
    let android_api = env::var("ZSTD_ANDROID_API").expect("missing ZSTD_ANDROID_API");
    println!("cargo:rerun-if-env-changed=ZSTD_ANDROID_API");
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
    let (target_arg, sysroot_arg) = ndk_target_and_sysroot();
    let out_dir = env_path("OUT_DIR");
    let zstd_marker = env_path("ZSTD_MARKER");
    let zstd_include = zstd_marker
        .parent()
        .expect("ZSTD_MARKER parent")
        .join("lib");

    bindgen::Builder::default()
        .clang_arg(&target_arg)
        .clang_arg(&sysroot_arg)
        .clang_arg(format!("-I{}", zstd_include.display()))
        .layout_tests(false)
        .generate_comments(false)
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
            |decompressDCtx|isError|getErrorName)",
        )
        .allowlist_type(
            "ZSTD_(CCtx|DCtx|CDict|DDict|cParameter|dParameter|format_e|ResetDirective)",
        )
        .allowlist_var(
            "ZSTD_(c_contentSizeFlag|c_checksumFlag|c_dictIDFlag|f_zstd1_magicless\
            |reset_session_only|PARAM_C_FORMAT|PARAM_D_FORMAT)",
        )
        .generate()
        .expect("generate zstd bindings")
        .write_to_file(out_dir.join("zstd_sys.rs"))
        .expect("write OUT_DIR/zstd_sys.rs");

    if env::var_os("CARGO_FEATURE_DICT_BUILDER").is_some() {
        bindgen::Builder::default()
            .clang_arg(&target_arg)
            .clang_arg(&sysroot_arg)
            .clang_arg(format!("-I{}", zstd_include.display()))
            .layout_tests(false)
            .generate_comments(false)
            .header_contents("zdict_wrapper.h", "#include \"zdict.h\"\n")
            .allowlist_function("ZDICT_(trainFromBuffer|isError|getErrorName)")
            .generate()
            .expect("generate zdict bindings")
            .write_to_file(out_dir.join("zdict_sys.rs"))
            .expect("write OUT_DIR/zdict_sys.rs");
    }
}
