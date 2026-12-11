use super::*;
use crate::display::Display;

fn attribute(d: &Display, c: EGLConfig, key: u32) -> Option<i32> {
    let mut out = 0;
    let f = backend::get()?.f.GetConfigAttrib?;
    // SAFETY: c is a config of d; EGL validates it and writes one integer.
    (unsafe { f(d.raw as _, c, key as _, &mut out) } != e::FALSE).then_some(out)
}

fn supports_wayland_window(d: &Display, c: EGLConfig) -> bool {
    [e::RED_SIZE, e::GREEN_SIZE, e::BLUE_SIZE]
        .iter()
        .all(|&key| attribute(d, c, key) == Some(8))
        && matches!(attribute(d, c, e::ALPHA_SIZE), Some(0 | 8))
}

fn requests_desktop_gl(mut a: *const i32) -> bool {
    // SAFETY: `a` is null or an EGL_NONE-terminated attribute list.
    unsafe {
        while !a.is_null() && *a != e::NONE as i32 {
            let (k, v) = (*a as u32, *a.add(1) as u32);
            a = a.add(2);
            if (k == e::RENDERABLE_TYPE || k == e::CONFORMANT) && (v & e::OPENGL_BIT) != 0 {
                return true;
            }
        }
    }
    false
}

pub unsafe fn GetConfigAttrib(d: EGLDisplay, c: EGLConfig, k: i32, out: *mut i32) -> EGLBoolean {
    if let Some(mg) = desktop_gl::active() {
        return desktop_gl::enter(mg, |mg| {
            // SAFETY: MobileGlues forwards to us with `IN_MG` and ORs `EGL_OPENGL_BIT` if needed.
            unsafe { (mg.get_config_attrib)(d, c, k, out) }
        });
    }
    let Ok(logical) = display::logical_target(d) else {
        return e::FALSE;
    };
    let raw = logical.as_ref().map_or(d, |l| l.raw as _);
    let r = call!(GetConfigAttrib, e::FALSE, raw, c, k, out);
    if r != e::FALSE
        && let Some(d) = logical
    {
        // SAFETY: the driver successfully wrote this EGLint above.
        unsafe {
            match k as u32 {
                e::NATIVE_VISUAL_ID => *out = 0,
                e::MIN_SWAP_INTERVAL => *out = 0,
                e::SURFACE_TYPE => {
                    *out &= !(e::PIXMAP_BIT as i32);
                    if !supports_wayland_window(&d, c) {
                        *out &= !(e::WINDOW_BIT as i32);
                    }
                }
                _ => {}
            }
        }
    }
    r
}

pub unsafe fn ChooseConfig(
    d: EGLDisplay,
    a: *const i32,
    out: *mut EGLConfig,
    capacity: i32,
    count: *mut i32,
) -> EGLBoolean {
    let mg = if requests_desktop_gl(a) {
        desktop_gl::ensure()
    } else {
        desktop_gl::probe()
    };
    if let Some(mg) = mg {
        return desktop_gl::enter(mg, |mg| {
            // SAFETY: MobileGlues rewrites `EGL_OPENGL_BIT` and re-enters with `IN_MG`.
            unsafe { (mg.choose_config)(d, a, out, capacity, count) }
        });
    }
    let Ok(logical) = display::logical_target(d) else {
        return e::FALSE;
    };
    let Some(display) = logical else {
        return call!(ChooseConfig, e::FALSE, d, a, out, capacity, count);
    };
    let raw = display.raw as EGLDisplay;
    let mut attrs = Vec::new();
    let mut surface = e::WINDOW_BIT as i32;
    let mut at = a;
    // SAFETY: eglChooseConfig takes pairs terminated by EGL_NONE.
    unsafe {
        while !at.is_null() && *at != e::NONE as i32 {
            let (k, v) = (*at, *at.add(1));
            at = at.add(2);
            if k == e::NATIVE_VISUAL_ID as i32 {
                continue;
            }
            if k == e::SURFACE_TYPE as i32 {
                surface = v
            }
            attrs.extend([k, v]);
        }
    }
    attrs.push(e::NONE as _);
    if count.is_null() || (!out.is_null() && capacity < 0) {
        backend::error(e::BAD_PARAMETER);
        return e::FALSE;
    }
    let mut n = 0;
    if call!(
        ChooseConfig,
        e::FALSE,
        raw,
        attrs.as_ptr(),
        ptr::null_mut(),
        0,
        &mut n
    ) == e::FALSE
    {
        return e::FALSE;
    }
    let mut configs = vec![ptr::null(); n as usize];
    if n > 0
        && call!(
            ChooseConfig,
            e::FALSE,
            raw,
            attrs.as_ptr(),
            configs.as_mut_ptr(),
            n,
            &mut n
        ) == e::FALSE
    {
        return e::FALSE;
    }
    configs.truncate(n as usize);
    configs.retain(|&c| {
        surface == e::DONT_CARE
            || (surface & e::PIXMAP_BIT as i32 == 0
                && (surface & e::WINDOW_BIT as i32 == 0 || supports_wayland_window(&display, c)))
    });
    // SAFETY: EGL guarantees room for capacity entries when configs is non-null.
    unsafe {
        if out.is_null() {
            *count = configs.len() as _
        } else {
            let copied = configs.len().min(capacity as usize);
            ptr::copy_nonoverlapping(configs.as_ptr(), out, copied);
            *count = copied as _;
        }
    }
    e::TRUE
}
