//! The 7 exported `wlr_*` `LD_PRELOAD` interposition entrypoints for unmodified `labwc`
//! (`wlroots 0.17.1`).

use crate::{
    allocator::create_allocator,
    backend::{backend_bgra_supported, backend_control, create_backend, is_rosetta_backend},
    gfxstream_proto::global_create,
    renderer::{create_renderer, is_rosetta_renderer},
    seat_bridge,
    sys::{
        wl_display, wlr_allocator, wlr_backend, wlr_backend_destroy, wlr_backend_is_multi,
        wlr_multi_backend_add, wlr_multi_backend_create, wlr_multi_for_each_backend, wlr_renderer,
        wlr_seat, wlr_session, wlr_shm_create_with_renderer,
    },
};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    mem, ptr,
};

#[repr(C)]
pub struct WlrPointerConstraintV1 {
    _private: [u8; 0],
}

fn env_selects_rosetta(var_name: &str) -> bool {
    std::env::var(var_name).is_ok_and(|val| val.contains("rosetta"))
}

pub(crate) fn filter_ld_preload(preload: &str) -> Option<String> {
    let kept: Vec<&str> = preload
        .split([':', ' '])
        .filter(|tok| !tok.is_empty() && !tok.contains("libwlroots-rosetta.so"))
        .collect();
    if kept.is_empty() {
        None
    } else {
        Some(kept.join(":"))
    }
}

fn strip_self_from_ld_preload() {
    let Ok(preload) = std::env::var("LD_PRELOAD") else {
        return;
    };
    if !preload.contains("libwlroots-rosetta.so") {
        return;
    }
    match filter_ld_preload(&preload) {
        Some(updated) => set_env("LD_PRELOAD", &updated),
        None => unset_env("LD_PRELOAD"),
    }
}

fn expose_graphics_lib_path() {
    let Ok(dir) = std::env::var("ROSETTA_GRAPHICS_LIB") else {
        return;
    };
    if dir.is_empty() {
        return;
    }
    match std::env::var("LD_LIBRARY_PATH") {
        Ok(cur) if !cur.is_empty() => {
            if !cur.contains(&dir) {
                set_env("LD_LIBRARY_PATH", &format!("{dir}:{cur}"));
            }
        }
        _ => set_env("LD_LIBRARY_PATH", &dir),
    }
    unset_env("ROSETTA_GRAPHICS_LIB");
}

fn set_env(key: &str, value: &str) {
    if let (Ok(k), Ok(v)) = (CString::new(key), CString::new(value)) {
        // SAFETY: invoked during single-threaded compositor startup before child processes spawn.
        unsafe {
            libc::setenv(k.as_ptr(), v.as_ptr(), 1);
        }
    }
}

fn unset_env(key: &str) {
    if let Ok(k) = CString::new(key) {
        // SAFETY: invoked during single-threaded compositor startup before child processes spawn.
        unsafe {
            libc::unsetenv(k.as_ptr());
        }
    }
}

unsafe fn dlsym_next(symbol: &CStr) -> *mut c_void {
    // SAFETY: `RTLD_NEXT` lookup for an interposed wlroots symbol.
    unsafe { libc::dlsym(libc::RTLD_NEXT, symbol.as_ptr()) }
}

unsafe extern "C" fn find_rosetta_subbackend(sub: *mut wlr_backend, data: *mut c_void) {
    // SAFETY: `data` points to a `*mut wlr_backend` slot on the caller's stack.
    unsafe {
        let out = data.cast::<*mut wlr_backend>();
        if (*out).is_null() && is_rosetta_backend(sub) {
            *out = sub;
        }
    }
}

unsafe fn unwrap_rosetta_backend(backend: *mut wlr_backend) -> *mut wlr_backend {
    if backend.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `backend` is a valid `wlr_backend` pointer.
    unsafe {
        if is_rosetta_backend(backend) {
            return backend;
        }
        if wlr_backend_is_multi(backend) {
            let mut found: *mut wlr_backend = ptr::null_mut();
            wlr_multi_for_each_backend(
                backend,
                Some(find_rosetta_subbackend),
                (&raw mut found).cast(),
            );
            return found;
        }
        ptr::null_mut()
    }
}

/// # Safety
/// Called by `labwc` via `LD_PRELOAD` matching wlroots 0.17 `wlr_backend_autocreate` ABI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wlr_backend_autocreate(
    display: *mut wl_display,
    session_ptr: *mut *mut wlr_session,
) -> *mut wlr_backend {
    if env_selects_rosetta("WLR_BACKENDS") {
        strip_self_from_ld_preload();
        expose_graphics_lib_path();
        if !session_ptr.is_null() {
            // SAFETY: caller passed a writable out-pointer for optional session.
            unsafe {
                *session_ptr = ptr::null_mut();
            }
        }
        // SAFETY: `display` is valid; multi-backend takes ownership of `rosetta`.
        unsafe {
            let multi = wlr_multi_backend_create(display);
            if multi.is_null() {
                return ptr::null_mut();
            }
            let rosetta = create_backend(display);
            if rosetta.is_null() {
                wlr_backend_destroy(multi);
                return ptr::null_mut();
            }
            if !wlr_multi_backend_add(multi, rosetta) {
                wlr_backend_destroy(rosetta);
                wlr_backend_destroy(multi);
                return ptr::null_mut();
            }
            return multi;
        }
    }
    // SAFETY: forwarding to the next `wlr_backend_autocreate` in `libwlroots`.
    unsafe {
        let sym = dlsym_next(c"wlr_backend_autocreate");
        if sym.is_null() {
            return ptr::null_mut();
        }
        let next: unsafe extern "C" fn(*mut wl_display, *mut *mut wlr_session) -> *mut wlr_backend =
            mem::transmute(sym);
        next(display, session_ptr)
    }
}

/// # Safety
/// Called by `labwc` via `LD_PRELOAD` matching wlroots 0.17 `wlr_renderer_autocreate` ABI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wlr_renderer_autocreate(backend: *mut wlr_backend) -> *mut wlr_renderer {
    // SAFETY: `backend` is a valid `wlr_backend` pointer from wlroots.
    unsafe {
        let rosetta = unwrap_rosetta_backend(backend);
        if !rosetta.is_null() {
            return create_renderer(backend_control(rosetta), backend_bgra_supported(rosetta));
        }
        let sym = dlsym_next(c"wlr_renderer_autocreate");
        if sym.is_null() {
            return ptr::null_mut();
        }
        let next: unsafe extern "C" fn(*mut wlr_backend) -> *mut wlr_renderer = mem::transmute(sym);
        next(backend)
    }
}

/// # Safety
/// Called by `labwc` via `LD_PRELOAD` matching wlroots 0.17 `wlr_allocator_autocreate` ABI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wlr_allocator_autocreate(
    backend: *mut wlr_backend,
    renderer: *mut wlr_renderer,
) -> *mut wlr_allocator {
    // SAFETY: `backend` and `renderer` are valid pointers from wlroots.
    unsafe {
        if !unwrap_rosetta_backend(backend).is_null() || is_rosetta_renderer(renderer) {
            return create_allocator();
        }
        let sym = dlsym_next(c"wlr_allocator_autocreate");
        if sym.is_null() {
            return ptr::null_mut();
        }
        let next: unsafe extern "C" fn(*mut wlr_backend, *mut wlr_renderer) -> *mut wlr_allocator =
            mem::transmute(sym);
        next(backend, renderer)
    }
}

/// # Safety
/// Called by `labwc` via `LD_PRELOAD` matching wlroots 0.17 `wlr_renderer_init_wl_display` ABI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wlr_renderer_init_wl_display(
    renderer: *mut wlr_renderer,
    wl_display: *mut wl_display,
) -> bool {
    // SAFETY: `renderer` and `wl_display` are valid pointers from wlroots.
    unsafe {
        if is_rosetta_renderer(renderer) {
            if wlr_shm_create_with_renderer(wl_display, 1, renderer).is_null() {
                eprintln!("wlroots-rosetta: wlr_shm_create_with_renderer failed");
                return false;
            }
            if !global_create(wl_display) {
                eprintln!("wlroots-rosetta: rosetta_gfxstream_global_create failed");
                return false;
            }
            return true;
        }
        let sym = dlsym_next(c"wlr_renderer_init_wl_display");
        if sym.is_null() {
            return false;
        }
        let next: unsafe extern "C" fn(*mut wlr_renderer, *mut wl_display) -> bool =
            mem::transmute(sym);
        next(renderer, wl_display)
    }
}

/// # Safety
/// Called by `labwc` via `LD_PRELOAD` matching wlroots 0.17 `wlr_seat_create` ABI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wlr_seat_create(
    display: *mut wl_display,
    name: *const c_char,
) -> *mut wlr_seat {
    // SAFETY: forwarding to `libwlroots` then attaching seat bridge when Rosetta is active.
    unsafe {
        let sym = dlsym_next(c"wlr_seat_create");
        if sym.is_null() {
            return ptr::null_mut();
        }
        let next: unsafe extern "C" fn(*mut wl_display, *const c_char) -> *mut wlr_seat =
            mem::transmute(sym);
        let seat = next(display, name);
        if !seat.is_null() && env_selects_rosetta("WLR_BACKENDS") {
            seat_bridge::attach_seat(display, seat);
        }
        seat
    }
}

/// # Safety
/// Called by `labwc` via `LD_PRELOAD` matching wlroots 0.17 pointer-constraint ABI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wlr_pointer_constraint_v1_send_activated(
    constraint: *mut WlrPointerConstraintV1,
) {
    // SAFETY: forwarding to `libwlroots` and notifying Android `DisplayRole`.
    unsafe {
        let sym = dlsym_next(c"wlr_pointer_constraint_v1_send_activated");
        if !sym.is_null() {
            let next: unsafe extern "C" fn(*mut WlrPointerConstraintV1) = mem::transmute(sym);
            next(constraint);
        }
        if env_selects_rosetta("WLR_BACKENDS") {
            seat_bridge::on_pointer_lock(true);
        }
    }
}

/// # Safety
/// Called by `labwc` via `LD_PRELOAD` matching wlroots 0.17 pointer-constraint ABI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wlr_pointer_constraint_v1_send_deactivated(
    constraint: *mut WlrPointerConstraintV1,
) {
    // SAFETY: forwarding to `libwlroots` and notifying Android `DisplayRole`.
    unsafe {
        let sym = dlsym_next(c"wlr_pointer_constraint_v1_send_deactivated");
        if !sym.is_null() {
            let next: unsafe extern "C" fn(*mut WlrPointerConstraintV1) = mem::transmute(sym);
            next(constraint);
        }
        if env_selects_rosetta("WLR_BACKENDS") {
            seat_bridge::on_pointer_lock(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::filter_ld_preload;

    #[test]
    fn strips_only_wlroots_rosetta_from_ld_preload() {
        assert_eq!(
            filter_ld_preload("/mnt/asl/graphics/lib/libwlroots-rosetta.so"),
            None
        );
        assert_eq!(
            filter_ld_preload("/a.so:/mnt/asl/graphics/lib/libwlroots-rosetta.so:/b.so"),
            Some("/a.so:/b.so".to_owned())
        );
    }
}
