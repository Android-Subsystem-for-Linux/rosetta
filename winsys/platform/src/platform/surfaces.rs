use super::*;
use crate::window::Window;

pub unsafe fn CreateWindowSurface(
    d: EGLDisplay,
    c: EGLConfig,
    id: EGLNativeWindowType,
    a: *const i32,
) -> EGLSurface {
    let Some(logical) = display::get(d) else {
        return call!(CreateWindowSurface, ptr::null(), d, c, id, a);
    };
    let raw = target!(d, ptr::null(), &[], ptr::null());
    let Some(name) = &logical.name else {
        backend::error(e::BAD_NATIVE_WINDOW);
        return ptr::null();
    };
    let Ok(xid) = id.try_into() else {
        backend::error(e::BAD_NATIVE_WINDOW);
        return ptr::null();
    };
    let (mut min, mut max) = (0, 0);
    if call!(
        GetConfigAttrib,
        ptr::null(),
        raw,
        c,
        e::MIN_SWAP_INTERVAL as _,
        &mut min
    ) == e::FALSE
        || call!(
            GetConfigAttrib,
            ptr::null(),
            raw,
            c,
            e::MAX_SWAP_INTERVAL as _,
            &mut max
        ) == e::FALSE
    {
        return ptr::null();
    }
    let window = match Window::new(name, xid, min..=max) {
        Ok(w) => w,
        Err(err) => {
            eprintln!("winsys: X11 window {xid:#x}: {err}");
            backend::error(e::BAD_NATIVE_WINDOW);
            return ptr::null();
        }
    };
    let surface = call!(
        CreateWindowSurface,
        ptr::null(),
        raw,
        c,
        window.handle() as _,
        a
    );
    display::surface(d, surface, Some(window));
    surface
}
pub unsafe fn CreatePlatformWindowSurface(
    d: EGLDisplay,
    c: EGLConfig,
    id: *mut c_void,
    mut a: *const EGLAttrib,
) -> EGLSurface {
    if display::get(d).is_none() {
        return call!(CreatePlatformWindowSurface, ptr::null(), d, c, id, a);
    }
    if id.is_null() {
        backend::error(e::BAD_NATIVE_WINDOW);
        return ptr::null();
    }
    let mut attrs = Vec::new();
    // SAFETY: on EGL's X11 platform native_window points to an Xlib Window; attributes are terminated pairs.
    unsafe {
        while !a.is_null() && *a != e::NONE as isize {
            for v in [*a, *a.add(1)] {
                let Ok(v) = i32::try_from(v) else {
                    backend::error(e::BAD_ATTRIBUTE);
                    return ptr::null();
                };
                attrs.push(v);
            }
            a = a.add(2);
        }
        attrs.push(e::NONE as _);
        CreateWindowSurface(d, c, *id.cast::<EGLNativeWindowType>(), attrs.as_ptr())
    }
}
pub unsafe fn CreatePlatformWindowSurfaceEXT(
    d: EGLDisplay,
    c: EGLConfig,
    id: *mut c_void,
    a: *const i32,
) -> EGLSurface {
    if display::get(d).is_none() {
        return call!(CreatePlatformWindowSurfaceEXT, ptr::null(), d, c, id, a);
    }
    if id.is_null() {
        backend::error(e::BAD_NATIVE_WINDOW);
        return ptr::null();
    }
    // SAFETY: the EXT X11 platform takes the address of the native XID and EGLint attributes.
    unsafe { CreateWindowSurface(d, c, *id.cast::<EGLNativeWindowType>(), a) }
}
macro_rules! pixmap {
    ($name:ident,$id:ty,$attr:ty) => {
        pub unsafe fn $name(d: EGLDisplay, c: EGLConfig, p: $id, a: *const $attr) -> EGLSurface {
            if display::get(d).is_some() {
                backend::error(e::BAD_MATCH);
                return ptr::null();
            }
            call!($name, ptr::null(), d, c, p, a)
        }
    };
}
pixmap!(CreatePixmapSurface, EGLNativePixmapType, i32);
pixmap!(CreatePlatformPixmapSurface, *mut c_void, EGLAttrib);
pixmap!(CreatePlatformPixmapSurfaceEXT, *mut c_void, i32);
pub unsafe fn CreatePbufferSurface(d: EGLDisplay, c: EGLConfig, a: *const i32) -> EGLSurface {
    let s = call!(
        CreatePbufferSurface,
        ptr::null(),
        target!(d, ptr::null(), &[], ptr::null()),
        c,
        a
    );
    display::surface(d, s, None);
    s
}
pub unsafe fn CreatePbufferFromClientBuffer(
    d: EGLDisplay,
    t: EGLenum,
    b: EGLClientBuffer,
    c: EGLConfig,
    a: *const i32,
) -> EGLSurface {
    let s = call!(
        CreatePbufferFromClientBuffer,
        ptr::null(),
        target!(d, ptr::null(), &[], ptr::null()),
        t,
        b,
        c,
        a
    );
    display::surface(d, s, None);
    s
}
pub unsafe fn DestroySurface(d: EGLDisplay, s: EGLSurface) -> EGLBoolean {
    let r = call!(
        DestroySurface,
        e::FALSE,
        target!(d, ptr::null(), &[s], e::FALSE),
        s
    );
    if r != e::FALSE {
        display::remove(d, s)
    }
    r
}

pub unsafe fn SwapBuffers(d: EGLDisplay, s: EGLSurface) -> EGLBoolean {
    let raw = target!(d, ptr::null(), &[s], e::FALSE);
    let Some(window) = display::window(s).or_else(|| {
        display::current(|c| {
            let f = backend::get()?.f.GetCurrentSurface?;
            // SAFETY: querying the thread's retained draw surface needs no writable output.
            (unsafe { f(e::DRAW as _) } == s)
                .then(|| c.draw.clone())
                .flatten()
        })
    }) else {
        return call!(SwapBuffers, e::FALSE, raw, s);
    };
    let Some(f) = backend::get().and_then(|b| b.f.SwapBuffers) else {
        return e::FALSE;
    };
    // SAFETY: the locked window retains its native buffers through the swap on this display.
    if unsafe { window.lock().unwrap().swap(raw, s, f) } {
        e::TRUE
    } else {
        backend::error(e::BAD_SURFACE);
        e::FALSE
    }
}
macro_rules! damage {
    ($name:ident) => {
        pub unsafe fn $name(d: EGLDisplay, s: EGLSurface, r: *mut i32, n: i32) -> EGLBoolean {
            if display::get(d).is_none() {
                return call!($name, e::FALSE, d, s, r, n);
            }
            if n < 0 || (n > 0 && r.is_null()) {
                backend::error(e::BAD_PARAMETER);
                return e::FALSE;
            }
            // SAFETY: damage is a hint; presenting the full buffer satisfies this EGL contract.
            unsafe { SwapBuffers(d, s) }
        }
    };
}
damage!(SwapBuffersWithDamageEXT);
damage!(SwapBuffersWithDamageKHR);
pub unsafe fn SwapInterval(d: EGLDisplay, n: i32) -> EGLBoolean {
    let raw = target!(d, ptr::null(), &[], e::FALSE);
    if display::get(d).is_some() {
        let (bound, window) = display::current(|c| (c.display, c.draw.clone()));
        if bound != d as usize {
            backend::error(e::BAD_SURFACE);
            return e::FALSE;
        }
        if let Some(w) = window {
            w.lock().unwrap().interval(n);
            return e::TRUE;
        }
    }
    call!(SwapInterval, e::FALSE, raw, n)
}
