use super::*;
use crate::{display::Display, window::Window};
use std::sync::{Arc, Mutex};

fn create_window_surface_for(
    d: EGLDisplay,
    logical: &Display,
    c: EGLConfig,
    win: EGLNativeWindowType,
    a: *const i32,
) -> EGLSurface {
    let raw = logical.raw as EGLDisplay;
    if win.is_null() {
        backend::error(e::BAD_NATIVE_WINDOW);
        return ptr::null();
    }
    let mut window = if logical.platform == Platform::Gbm {
        match Window::new_gbm(win) {
            Ok(w) => w,
            Err(err) => {
                eprintln!("asl-egl: GBM surface {win:p}: {err}");
                backend::error(e::BAD_NATIVE_WINDOW);
                return ptr::null();
            }
        }
    } else {
        if logical.wl_display == 0 {
            backend::error(e::BAD_NATIVE_WINDOW);
            return ptr::null();
        }
        let mut max = 1;
        if call!(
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
        match Window::new(logical.wl_display as *mut c_void, win, 0..=max.max(1)) {
            Ok(w) => w,
            Err(err) => {
                eprintln!("asl-egl: Wayland window {win:p}: {err}");
                backend::error(e::BAD_NATIVE_WINDOW);
                return ptr::null();
            }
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

unsafe fn filter_surface_attrs<T: Copy + TryInto<i64>>(attrs: *const T) -> Option<Vec<i32>> {
    // SAFETY: caller supplies null or an EGL_NONE-terminated attribute pair list.
    match unsafe { collect_attr_pairs(attrs) }
        .and_then(|pairs| crate::logic::filter_surface_attrs_pairs(&pairs))
    {
        Ok(filtered) => Some(filtered),
        Err(err) => {
            backend::error(err);
            None
        }
    }
}

pub unsafe fn CreateWindowSurface(
    d: EGLDisplay,
    c: EGLConfig,
    win: EGLNativeWindowType,
    a: *const i32,
) -> EGLSurface {
    let Ok(logical) = display::logical_target(d) else {
        return ptr::null();
    };
    let Some(logical) = logical else {
        if d.is_null() {
            backend::error(e::BAD_DISPLAY);
            return ptr::null();
        }
        // SAFETY: caller supplies null or an EGL_NONE-terminated attribute list.
        let Some(filtered) = (unsafe { filter_surface_attrs(a) }) else {
            return ptr::null();
        };
        return call!(
            CreateWindowSurface,
            ptr::null(),
            d,
            c,
            win,
            filtered.as_ptr()
        );
    };
    // SAFETY: caller supplies null or an EGL_NONE-terminated attribute list.
    let Some(filtered) = (unsafe { filter_surface_attrs(a) }) else {
        return ptr::null();
    };
    create_window_surface_for(d, &logical, c, win, filtered.as_ptr())
}

pub unsafe fn CreatePlatformWindowSurface(
    d: EGLDisplay,
    c: EGLConfig,
    win: *mut c_void,
    a: *const EGLAttrib,
) -> EGLSurface {
    let Ok(logical) = display::logical_target(d) else {
        return ptr::null();
    };
    let Some(logical) = logical else {
        return call!(CreatePlatformWindowSurface, ptr::null(), d, c, win, a);
    };
    if win.is_null() {
        backend::error(e::BAD_NATIVE_WINDOW);
        return ptr::null();
    }
    // SAFETY: EGL_KHR_platform_wayland passes struct wl_egl_window* directly and EGL_NONE-terminated pairs.
    let Some(attrs) = (unsafe { filter_surface_attrs(a) }) else {
        return ptr::null();
    };
    create_window_surface_for(d, &logical, c, win, attrs.as_ptr())
}

pub unsafe fn CreatePlatformWindowSurfaceEXT(
    d: EGLDisplay,
    c: EGLConfig,
    win: *mut c_void,
    a: *const i32,
) -> EGLSurface {
    let Ok(logical) = display::logical_target(d) else {
        return ptr::null();
    };
    let Some(logical) = logical else {
        return call!(CreatePlatformWindowSurfaceEXT, ptr::null(), d, c, win, a);
    };
    if win.is_null() {
        backend::error(e::BAD_NATIVE_WINDOW);
        return ptr::null();
    }
    // SAFETY: caller supplies null or an EGL_NONE-terminated attribute list.
    let Some(attrs) = (unsafe { filter_surface_attrs(a) }) else {
        return ptr::null();
    };
    create_window_surface_for(d, &logical, c, win, attrs.as_ptr())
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
    if d.is_null() {
        backend::error(e::BAD_DISPLAY);
        return ptr::null();
    }
    let raw = target!(d, ptr::null(), &[], ptr::null());
    // SAFETY: caller supplies null or an EGL_NONE-terminated attribute list.
    let Some(filtered) = (unsafe { filter_surface_attrs(a) }) else {
        return ptr::null();
    };
    let s = call!(CreatePbufferSurface, ptr::null(), raw, c, filtered.as_ptr());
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

fn swap_buffers_resolved(
    raw: EGLDisplay,
    window: Option<Arc<Mutex<Window>>>,
    s: EGLSurface,
    damage: Option<&[i32]>,
) -> EGLBoolean {
    let Some(window) = window.or_else(|| {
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
    match backend::lock_unpoisoned(&window).swap(damage, || unsafe { f(raw, s) } != e::FALSE) {
        Ok(()) => e::TRUE,
        Err(err) => {
            eprintln!("asl-egl: presenting EGL surface {s:p}: {err}");
            backend::error(e::BAD_SURFACE);
            e::FALSE
        }
    }
}

pub unsafe fn SwapBuffers(d: EGLDisplay, s: EGLSurface) -> EGLBoolean {
    if let Some(mg) = desktop_gl::active() {
        return desktop_gl::enter(mg, |mg| {
            // SAFETY: MobileGlues runs optional FSR1/resolution hooks and re-enters with `IN_MG`.
            unsafe { (mg.swap_buffers)(d, s) }
        });
    }
    let Some((raw, _, window)) = display::target_with_window(d, s) else {
        return e::FALSE;
    };
    swap_buffers_resolved(raw, window, s, None)
}

macro_rules! damage {
    ($name:ident, $mg_field:ident) => {
        pub unsafe fn $name(d: EGLDisplay, s: EGLSurface, r: *mut i32, n: i32) -> EGLBoolean {
            if let Some(mg) = desktop_gl::active() {
                return desktop_gl::enter(mg, |mg| {
                    // SAFETY: MobileGlues handles damage swap hooks and re-enters with `IN_MG`.
                    unsafe { (mg.$mg_field)(d, s, r, n) }
                });
            }
            let Some((raw, is_logical, window)) = display::target_with_window(d, s) else {
                return e::FALSE;
            };
            if !is_logical {
                return call!($name, e::FALSE, d, s, r, n);
            }
            if n < 0 || (n > 0 && r.is_null()) {
                backend::error(e::BAD_PARAMETER);
                return e::FALSE;
            }
            let rects = if n > 0 {
                // SAFETY: caller supplies `n` 4-element `[x, y, w, h]` damage rectangles.
                Some(unsafe { std::slice::from_raw_parts(r, (n as usize) * 4) })
            } else {
                None
            };
            swap_buffers_resolved(raw, window, s, rects)
        }
    };
}
damage!(SwapBuffersWithDamageEXT, swap_buffers_with_damage_ext);
damage!(SwapBuffersWithDamageKHR, swap_buffers_with_damage_khr);

pub unsafe fn SwapInterval(d: EGLDisplay, n: i32) -> EGLBoolean {
    let Ok(logical) = display::logical_target(d) else {
        return e::FALSE;
    };
    let raw = logical.as_ref().map_or(d, |l| l.raw as _);
    if logical.is_some() {
        let (bound, window) = display::current(|c| (c.display, c.draw.clone()));
        if bound != d as usize {
            backend::error(e::BAD_SURFACE);
            return e::FALSE;
        }
        if let Some(w) = window {
            backend::lock_unpoisoned(&w).interval(n);
            return e::TRUE;
        }
    }
    call!(SwapInterval, e::FALSE, raw, n)
}

pub unsafe fn QuerySurface(
    d: EGLDisplay,
    s: EGLSurface,
    attribute: EGLint,
    value: *mut EGLint,
) -> EGLBoolean {
    let Some((raw, is_logical, _window)) = display::target_with_window(d, s) else {
        return e::FALSE;
    };
    if attribute as u32 == e::GL_COLORSPACE {
        if d.is_null() {
            backend::error(e::BAD_DISPLAY);
            return e::FALSE;
        }
        if s.is_null() {
            backend::error(e::BAD_SURFACE);
            return e::FALSE;
        }
        if value.is_null() {
            backend::error(e::BAD_PARAMETER);
            return e::FALSE;
        }
        if !is_logical {
            let mut dummy = 0;
            if call!(
                QuerySurface,
                e::FALSE,
                raw,
                s,
                e::CONFIG_ID as EGLint,
                &mut dummy
            ) == e::FALSE
            {
                return e::FALSE;
            }
        }
        // SAFETY: `value` is verified non-null above.
        unsafe { *value = e::GL_COLORSPACE_LINEAR as EGLint };
        return e::TRUE;
    }
    if is_logical && attribute as u32 == e::BUFFER_AGE_EXT {
        if s.is_null() {
            backend::error(e::BAD_SURFACE);
            return e::FALSE;
        }
        if value.is_null() {
            backend::error(e::BAD_PARAMETER);
            return e::FALSE;
        }
        let (is_current_draw, window) = display::current(|c| {
            (
                c.display == d as usize && c.draw_surface() == s as usize,
                c.draw.clone(),
            )
        });
        if !is_current_draw {
            backend::error(e::BAD_SURFACE);
            return e::FALSE;
        }
        let age = window.map_or(0, |w| backend::lock_unpoisoned(&w).buffer_age());
        // SAFETY: `value` is verified non-null above.
        unsafe { *value = age };
        return e::TRUE;
    }
    call!(QuerySurface, e::FALSE, raw, s, attribute, value)
}
