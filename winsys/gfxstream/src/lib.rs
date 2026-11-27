//! X11 presentation and ownership of Linux gfxstream native windows.
#![cfg(target_os = "linux")]
#[path = "../api.rs"]
mod api;
mod bridge;
mod native;
mod present;
mod window;

use api::{OpenWindow, Swap, WindowApi};
use std::{ffi::c_void, ptr};
use window::Window;

impl Window {
    unsafe extern "C" fn open(name: *const u8, len: usize, xid: u32) -> OpenWindow {
        // SAFETY: the platform passes a borrowed Rust str for the duration of this call.
        let name = unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(name, len)) };
        match Window::new(name, xid) {
            Ok(mut win) => {
                let native = win.handle();
                OpenWindow {
                    state: Box::into_raw(Box::new(win)).cast(),
                    native,
                }
            }
            Err(e) => {
                eprintln!("winsys: X11 window {xid:#x}: {e}");
                OpenWindow {
                    state: ptr::null_mut(),
                    native: 0,
                }
            }
        }
    }

    unsafe extern "C" fn submit(
        state: *mut c_void,
        d: *const c_void,
        s: *const c_void,
        f: Swap,
    ) -> bool {
        // SAFETY: the platform holds this window's mutex and retains the EGL objects and entry point.
        let window = unsafe { &mut *state.cast::<Self>() };
        // SAFETY: f is the configured provider's EGL swap and d/s are its display and surface.
        match window.swap(|| unsafe { f(d, s) } != 0) {
            Ok(()) => true,
            Err(e) => {
                eprintln!("winsys: presenting EGL surface {s:p}: {e}");
                false
            }
        }
    }

    unsafe extern "C" fn set_interval(state: *mut c_void, interval: i32) {
        // SAFETY: the platform's window mutex grants exclusive access.
        unsafe { (&mut *state.cast::<Self>()).interval(interval) };
    }

    unsafe extern "C" fn close(state: *mut c_void) {
        // SAFETY: the last platform owner returns the unique allocation created in open.
        drop(unsafe { Box::from_raw(state.cast::<Self>()) });
    }
}

#[unsafe(no_mangle)]
static winsys_window_api: WindowApi = WindowApi {
    create: Window::open,
    swap: Window::submit,
    interval: Window::set_interval,
    destroy: Window::close,
};
