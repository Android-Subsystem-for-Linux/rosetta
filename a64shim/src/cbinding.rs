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

#[cfg(feature = "direct-probes")]
pub mod capstone_api {
    //! 复用 Gum devkit 静态库里的 capstone(符号经 frida 重命名)。
    use super::gum;
    pub const CS_ARCH_ARM64: usize = 1;
    pub const CS_MODE_ARM: usize = 0;
    pub const CS_OPT_DETAIL: usize = 2;
    pub const CS_OPT_ON: usize = 3;
    unsafe extern "C" {
        #[link_name = "_frida_cs_open"]
        pub fn cs_open(arch: usize, mode: usize, handle: *mut usize) -> u32;
        #[link_name = "_frida_cs_option"]
        pub fn cs_option(handle: usize, option: usize, value: usize) -> u32;
        #[link_name = "_frida_cs_disasm"]
        pub fn cs_disasm(
            handle: usize,
            code: *const u8,
            code_size: usize,
            address: u64,
            count: usize,
            insn: *mut *mut gum::cs_insn,
        ) -> usize;
        #[link_name = "_frida_cs_free"]
        pub fn cs_free(insn: *mut gum::cs_insn, count: usize);
        #[link_name = "_frida_cs_close"]
        pub fn cs_close(handle: *mut usize) -> u32;
    }
}

#[cfg(any(feature = "direct-probes", feature = "window-probes"))]
#[allow(non_camel_case_types, non_snake_case, non_upper_case_globals, dead_code)]
pub mod ndk_log {
    include!(concat!(env!("OUT_DIR"), "/ffi_ndk_log.rs"));
}
