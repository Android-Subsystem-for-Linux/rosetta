//! 由 bindgen 生成的共享协议和宿主 C ABI,不包含手写外部声明。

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
