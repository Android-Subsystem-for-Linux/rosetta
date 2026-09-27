//! 直接 C 导入只来自固定版本的 Frida Gum 头文件。

#[allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code
)]
pub mod gum {
    include!(concat!(env!("OUT_DIR"), "/ffi_gum.rs"));
}

#[allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code
)]
pub mod sysmsg {
    include!(concat!(env!("OUT_DIR"), "/ffi_sysmsg.rs"));
}

#[allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code
)]
pub mod ndk_signals {
    include!(concat!(env!("OUT_DIR"), "/ffi_ndk_signals.rs"));
}

#[allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code
)]
pub mod ndk_sockets {
    include!(concat!(env!("OUT_DIR"), "/ffi_ndk_sockets.rs"));
}

#[cfg(any(feature = "direct-probes", feature = "window-probes"))]
#[allow(non_camel_case_types, non_snake_case, non_upper_case_globals, dead_code)]
pub mod ndk_log {
    include!(concat!(env!("OUT_DIR"), "/ffi_ndk_log.rs"));
}
