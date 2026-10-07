//! 上游 systrap 协议和 ndk-sys 未覆盖的宿主 C ABI，由 bindgen 生成。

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
pub mod bionic {
    include!(concat!(env!("OUT_DIR"), "/ffi_bionic_extensions.rs"));
}
