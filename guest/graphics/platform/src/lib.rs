//! Private Wayland EGL platform loaded underneath MobileGlues in the Linux guest.
#![cfg(target_os = "linux")]
mod backend;
mod display;
mod platform;
mod window;

#[allow(
    dead_code,
    non_snake_case,
    non_camel_case_types,
    non_upper_case_globals,
    clippy::all,
    reason = "generated Khronos EGL ABI and dispatch"
)]
mod egl {
    use std::ffi::c_void;
    type khronos_utime_nanoseconds_t = u64;
    type khronos_uint64_t = u64;
    type khronos_ssize_t = isize;
    type EGLint = i32;
    type EGLNativeDisplayType = *mut c_void;
    type EGLNativeWindowType = *mut c_void;
    type EGLNativePixmapType = *mut c_void;
    type NativeWindowType = EGLNativeWindowType;
    type NativePixmapType = EGLNativePixmapType;
    type NativeDisplayType = EGLNativeDisplayType;
    include!(concat!(env!("OUT_DIR"), "/platform.rs"));
}
