//! Direct static entrypoints invoked by `labwc` (`compositor_backend.h`) to instantiate the
//! zero-guest-GLES ASL backend, renderer, allocator, and seat bridge.

use crate::{
    allocator::create_allocator,
    backend::{backend_bgra_supported, backend_control, create_backend, is_asl_backend},
    renderer::create_renderer,
    seat_bridge,
    sys::{
        wl_display, wl_display_get_event_loop, wlr_allocator, wlr_backend, wlr_backend_destroy,
        wlr_backend_is_multi, wlr_multi_backend_add, wlr_multi_backend_create,
        wlr_multi_for_each_backend, wlr_renderer, wlr_seat, wlr_text_input_manager_v3,
    },
};
use std::{
    ffi::{CString, c_void},
    ptr,
};

const GRAPHICS_LIB_DIR: &str = "/mnt/asl/graphics/lib";

fn expose_graphics_lib_path() {
    match std::env::var("LD_LIBRARY_PATH") {
        Ok(cur) if !cur.is_empty() => {
            if !cur.split(':').any(|tok| tok == GRAPHICS_LIB_DIR) {
                set_env("LD_LIBRARY_PATH", &format!("{GRAPHICS_LIB_DIR}:{cur}"));
            }
        }
        _ => set_env("LD_LIBRARY_PATH", GRAPHICS_LIB_DIR),
    }
}

fn set_env(key: &str, value: &str) {
    if let (Ok(k), Ok(v)) = (CString::new(key), CString::new(value)) {
        // SAFETY: invoked during single-threaded compositor startup before child processes spawn.
        unsafe {
            libc::setenv(k.as_ptr(), v.as_ptr(), 1);
        }
    }
}

unsafe extern "C" fn find_asl_subbackend(sub: *mut wlr_backend, data: *mut c_void) {
    // SAFETY: `data` points to a `*mut wlr_backend` slot on the caller's stack.
    unsafe {
        let out = data.cast::<*mut wlr_backend>();
        if (*out).is_null() && is_asl_backend(sub) {
            *out = sub;
        }
    }
}

unsafe fn unwrap_asl_backend(backend: *mut wlr_backend) -> *mut wlr_backend {
    if backend.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `backend` is a valid `wlr_backend` pointer.
    unsafe {
        if is_asl_backend(backend) {
            return backend;
        }
        if wlr_backend_is_multi(backend) {
            let mut found: *mut wlr_backend = ptr::null_mut();
            wlr_multi_for_each_backend(backend, Some(find_asl_subbackend), (&raw mut found).cast());
            return found;
        }
        ptr::null_mut()
    }
}

/// # Safety
/// Called by `labwc` during `server_init` with a valid `wl_display`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn compositor_backend_create(display: *mut wl_display) -> *mut wlr_backend {
    // Expose `/mnt/asl/graphics/lib` for child apps launched by the compositor without loading
    // guest GLES into the compositor process itself.
    expose_graphics_lib_path();

    // SAFETY: `display` is valid; multi-backend takes ownership of `asl`.
    unsafe {
        let event_loop = wl_display_get_event_loop(display);
        let multi = wlr_multi_backend_create(event_loop);
        if multi.is_null() {
            return ptr::null_mut();
        }
        let asl = create_backend(display);
        if asl.is_null() {
            wlr_backend_destroy(multi);
            return ptr::null_mut();
        }
        if !wlr_multi_backend_add(multi, asl) {
            wlr_backend_destroy(asl);
            wlr_backend_destroy(multi);
            return ptr::null_mut();
        }
        multi
    }
}

/// # Safety
/// Called by `labwc` with the `wlr_backend` returned by `compositor_backend_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn compositor_renderer_create(
    backend: *mut wlr_backend,
) -> *mut wlr_renderer {
    // SAFETY: `backend` is a valid `wlr_backend` created by `compositor_backend_create`.
    unsafe {
        let asl = unwrap_asl_backend(backend);
        if asl.is_null() {
            return ptr::null_mut();
        }
        create_renderer(backend_control(asl), backend_bgra_supported(asl))
    }
}

/// # Safety
/// Called by `labwc` during `server_init` or GPU recovery.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn compositor_allocator_create() -> *mut wlr_allocator {
    create_allocator()
}

/// # Safety
/// Called by `labwc` immediately after `seat_init` with valid Wayland pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn compositor_seat_attach(
    display: *mut wl_display,
    seat: *mut wlr_seat,
    text_input_manager: *mut wlr_text_input_manager_v3,
) {
    // SAFETY: caller provides valid pointers on the compositor's main Wayland thread.
    unsafe {
        seat_bridge::attach_seat(display, seat, text_input_manager);
    }
}

/// # Safety
/// Called by `labwc` on the compositor's main Wayland thread when pointer lock state changes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn compositor_pointer_lock_changed(locked: bool) {
    // SAFETY: called on the compositor's main Wayland thread.
    unsafe {
        seat_bridge::on_pointer_lock(locked);
    }
}
