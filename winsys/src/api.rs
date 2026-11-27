// The registry spells public identifiers and parameter names as in the C headers.
#[allow(
    non_camel_case_types,
    non_upper_case_globals,
    non_snake_case,
    dead_code,
    clippy::all
)]
pub(crate) mod egl {
    use std::ffi::c_void;
    type khronos_utime_nanoseconds_t = u64;
    type khronos_uint64_t = u64;
    type khronos_ssize_t = isize;
    type EGLint = i32;
    type EGLNativeDisplayType = *mut c_void;
    type EGLNativeWindowType = libc::c_ulong;
    type EGLNativePixmapType = libc::c_ulong;
    type NativeWindowType = EGLNativeWindowType;
    type NativePixmapType = EGLNativePixmapType;
    type NativeDisplayType = EGLNativeDisplayType;
    include!(concat!(env!("OUT_DIR"), "/egl.rs"));
}

#[cfg(target_os = "linux")]
#[allow(
    non_camel_case_types,
    non_upper_case_globals,
    non_snake_case,
    dead_code,
    clippy::all
)]
pub(crate) mod glx {
    include!(concat!(env!("OUT_DIR"), "/glx.rs"));
}
