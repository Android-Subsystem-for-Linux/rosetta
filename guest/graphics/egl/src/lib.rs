//! Wayland EGL platform and zero-copy gfxstream window presentation for the Linux guest.
#![cfg(target_os = "linux")]
mod backend;
mod bridge;
mod desktop_gl;
mod display;
mod formats;
mod gbm;
mod logic;
mod native;
mod platform;
mod syncobj;
mod wayland;
mod wayland_client;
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
    include!(concat!(env!("OUT_DIR"), "/egl_dispatch.rs"));
}
