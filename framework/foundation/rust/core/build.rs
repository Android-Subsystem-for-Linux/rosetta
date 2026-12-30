use std::env;

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("android") {
        return;
    }

    // NDK API 29 Bionic <sys/system_properties.h> bindings.
    let sys_builder = rust_build_support::android_ndk_bindgen("NDK_SYS_ANDROID_API")
        .header_contents("system_wrapper.h", "#include <sys/system_properties.h>\n")
        .allowlist_function("__system_property_(find|read_callback)")
        .allowlist_type("prop_info");
    rust_build_support::write_bindings(
        sys_builder,
        "system_sys.rs",
        "Android Bionic system properties",
    );
}
