use std::env;

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("android") {
        return;
    }
    let include_dir = rust_build_support::marker_dir("ADRENOTOOLS_MARKER").join("include");
    let builder = rust_build_support::android_ndk_bindgen("ADRENOTOOLS_ANDROID_API")
        .clang_arg(format!("-I{}", include_dir.display()))
        .default_enum_style(bindgen::EnumVariation::Consts)
        .prepend_enum_name(false)
        .header_contents(
            "adrenotools_wrapper.h",
            "#include \"adrenotools/driver.h\"\n\
             typedef typeof(adrenotools_open_libvulkan) *asl_adrenotools_open_libvulkan_fn;\n",
        )
        .allowlist_type("asl_adrenotools_open_libvulkan_fn")
        .allowlist_var("ADRENOTOOLS_DRIVER_.*");
    rust_build_support::write_bindings(builder, "adrenotools_sys.rs", "adrenotools");
}
