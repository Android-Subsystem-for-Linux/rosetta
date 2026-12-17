use std::{env, path::PathBuf};

fn env_path(key: &str) -> PathBuf {
    println!("cargo:rerun-if-env-changed={key}");
    PathBuf::from(env::var_os(key).unwrap_or_else(|| panic!("missing {key} from the Bazel build")))
}

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("android") {
        return;
    }
    let clang = env_path("CLANG_PATH");
    let android_api = env::var("ADRENOTOOLS_ANDROID_API").expect("missing ADRENOTOOLS_ANDROID_API");
    println!("cargo:rerun-if-env-changed=ADRENOTOOLS_ANDROID_API");
    let sysroot = clang
        .parent()
        .and_then(|bin| bin.parent())
        .map(|prebuilt| prebuilt.join("sysroot"))
        .unwrap_or_else(|| panic!("invalid CLANG_PATH: {}", clang.display()));

    let out_dir = env_path("OUT_DIR");
    let marker = env_path("ADRENOTOOLS_MARKER");
    let include_dir = marker
        .parent()
        .expect("ADRENOTOOLS_MARKER parent")
        .join("include");

    bindgen::Builder::default()
        .clang_arg(format!("--target=aarch64-linux-android{android_api}"))
        .clang_arg(format!("--sysroot={}", sysroot.display()))
        .clang_arg(format!("-I{}", include_dir.display()))
        .layout_tests(false)
        .generate_comments(false)
        .default_enum_style(bindgen::EnumVariation::Consts)
        .prepend_enum_name(false)
        .header_contents(
            "adrenotools_wrapper.h",
            "#include \"adrenotools/driver.h\"\n\
             typedef typeof(adrenotools_open_libvulkan) *asl_adrenotools_open_libvulkan_fn;\n",
        )
        .allowlist_type("asl_adrenotools_open_libvulkan_fn")
        .allowlist_var("ADRENOTOOLS_DRIVER_.*")
        .generate()
        .expect("generate adrenotools bindings")
        .write_to_file(out_dir.join("adrenotools_sys.rs"))
        .expect("write OUT_DIR/adrenotools_sys.rs");
}
