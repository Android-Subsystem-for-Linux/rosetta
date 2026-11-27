#![allow(non_snake_case, reason = "handlers follow the Khronos EGL registry")]
use crate::{
    backend, display,
    egl::{self as e, types::*},
};
use std::{
    ffi::{CStr, c_char, c_void},
    ptr,
};
macro_rules! call {
    ($name:ident, $fail:expr $(, $arg:expr)*) => {{
        let Some(f) = backend::get().and_then(|b| b.f.$name) else {
            backend::error(e::BAD_PARAMETER); return $fail;
        };
        // SAFETY: the generated EGL signature and the enclosing handler share the pointer contract.
        unsafe { f($($arg),*) }
    }};
}
macro_rules! target {
    ($d:expr, $ctx:expr, $surfaces:expr, $fail:expr) => {
        match display::target($d, $ctx, $surfaces) {
            Some(raw) => raw,
            None => return $fail,
        }
    };
}
mod surfaces;
pub use surfaces::*;
mod config;
pub use config::*;

fn native_x11() -> bool {
    backend::get().is_some_and(|b| b.native_x11)
}

pub unsafe fn GetDisplay(id: EGLNativeDisplayType) -> EGLDisplay {
    if native_x11() {
        return call!(GetDisplay, ptr::null(), id);
    }
    display::acquire(id, None).unwrap_or_else(|error| {
        backend::error(error);
        ptr::null()
    })
}
unsafe fn platform_display<T: Copy + TryInto<i32>>(
    platform: EGLenum,
    id: *mut c_void,
    mut attrs: *const T,
) -> EGLDisplay {
    if platform != e::PLATFORM_X11_KHR {
        backend::error(e::BAD_PARAMETER);
        return ptr::null();
    }
    let mut screen = None;
    // SAFETY: the X11 platform attribute list contains integer pairs terminated by EGL_NONE.
    unsafe {
        while !attrs.is_null() {
            let key = (*attrs).try_into().ok();
            if key == Some(e::NONE as i32) {
                break;
            }
            let val = (*attrs.add(1)).try_into().ok();
            if key != Some(e::PLATFORM_X11_SCREEN_KHR as i32) || val.is_none_or(|n| n < 0) {
                backend::error(e::BAD_ATTRIBUTE);
                return ptr::null();
            }
            screen = val;
            attrs = attrs.add(2);
        }
    }
    display::acquire(id, screen).unwrap_or_else(|error| {
        backend::error(error);
        ptr::null()
    })
}
pub unsafe fn GetPlatformDisplay(p: EGLenum, id: *mut c_void, a: *const EGLAttrib) -> EGLDisplay {
    if native_x11() {
        return call!(GetPlatformDisplay, ptr::null(), p, id, a);
    }
    // SAFETY: EGL 1.5 supplies an EGLAttrib list.
    unsafe { platform_display(p, id, a) }
}
pub unsafe fn GetPlatformDisplayEXT(p: EGLenum, id: *mut c_void, a: *const EGLint) -> EGLDisplay {
    if native_x11() {
        return call!(GetPlatformDisplayEXT, ptr::null(), p, id, a);
    }
    // SAFETY: EXT_platform_base supplies an EGLint list.
    unsafe { platform_display(p, id, a) }
}
pub unsafe fn GetProcAddress(p: *const c_char) -> __eglMustCastToProperFunctionPointerType {
    if p.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: EGL takes a NUL-terminated command name.
    let name = unsafe { CStr::from_ptr(p) };
    if name.to_bytes().starts_with(b"egl") {
        let found = e::exported(name.to_bytes());
        if !found.is_null() || !native_x11() {
            return found.cast();
        }
    }
    let native = call!(GetProcAddress, ptr::null_mut(), p);
    if native.is_null() && name.to_bytes().starts_with(b"gl") {
        return backend::get()
            .and_then(|b| b.gles_proc(name))
            .unwrap_or(ptr::null_mut())
            .cast();
    }
    native
}
pub unsafe fn GetError() -> EGLint {
    let ours = backend::take_error();
    let raw = call!(GetError, e::NOT_INITIALIZED as i32);
    if ours != e::SUCCESS as i32 { ours } else { raw }
}
pub unsafe fn QueryString(d: EGLDisplay, k: EGLint) -> *const c_char {
    if !native_x11() && d.is_null() && k == e::EXTENSIONS as i32 {
        return c"EGL_EXT_client_extensions EGL_EXT_platform_base EGL_EXT_platform_x11 EGL_KHR_platform_x11".as_ptr();
    }
    call!(
        QueryString,
        ptr::null(),
        target!(d, ptr::null(), &[], ptr::null()),
        k
    )
}
pub unsafe fn Initialize(d: EGLDisplay, major: *mut i32, minor: *mut i32) -> EGLBoolean {
    display::initialize(d, major, minor)
}
pub unsafe fn Terminate(d: EGLDisplay) -> EGLBoolean {
    display::terminate(d)
}

pub unsafe fn CreateContext(
    d: EGLDisplay,
    c: EGLConfig,
    share: EGLContext,
    a: *const i32,
) -> EGLContext {
    let ctx = call!(
        CreateContext,
        ptr::null(),
        target!(d, share, &[], ptr::null()),
        c,
        share,
        a
    );
    display::context(d, ctx, true);
    ctx
}
pub unsafe fn DestroyContext(d: EGLDisplay, c: EGLContext) -> EGLBoolean {
    let r = call!(DestroyContext, e::FALSE, target!(d, c, &[], e::FALSE), c);
    if r != e::FALSE {
        display::context(d, c, false)
    }
    r
}
pub unsafe fn MakeCurrent(
    d: EGLDisplay,
    draw: EGLSurface,
    read: EGLSurface,
    c: EGLContext,
) -> EGLBoolean {
    let Some(binding) = display::Binding::prepare(d, c, draw, read) else {
        return e::FALSE;
    };
    let r = call!(MakeCurrent, e::FALSE, display::raw(d), draw, read, c);
    if r != e::FALSE {
        display::set_current(binding);
    }
    r
}
pub unsafe fn GetCurrentDisplay() -> EGLDisplay {
    let current = display::current(|c| c.display);
    if current != 0 {
        return current as _;
    }
    call!(GetCurrentDisplay, ptr::null())
}
pub unsafe fn ReleaseThread() -> EGLBoolean {
    let r = call!(ReleaseThread, e::FALSE);
    if r != e::FALSE {
        display::set_current(display::Binding::default())
    }
    r
}
