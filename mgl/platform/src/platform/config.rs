use super::*;
use crate::display::Display;

fn attribute(d: &Display, c: EGLConfig, key: u32) -> Option<i32> {
    let mut out = 0;
    let f = backend::get()?.f.GetConfigAttrib?;
    // SAFETY: c is a config of d; EGL validates it and writes one integer.
    (unsafe { f(d.raw as _, c, key as _, &mut out) } != e::FALSE).then_some(out)
}
fn visual(d: &Display, c: EGLConfig) -> u32 {
    if ![e::RED_SIZE, e::GREEN_SIZE, e::BLUE_SIZE]
        .iter()
        .all(|&key| attribute(d, c, key) == Some(8))
    {
        return 0;
    }
    match attribute(d, c, e::ALPHA_SIZE) {
        Some(8) if d.rgba != 0 => d.rgba,
        Some(0 | 8) => d.rgb,
        _ => 0,
    }
}
pub unsafe fn GetConfigAttrib(d: EGLDisplay, c: EGLConfig, k: i32, out: *mut i32) -> EGLBoolean {
    let r = call!(
        GetConfigAttrib,
        e::FALSE,
        target!(d, ptr::null(), &[], e::FALSE),
        c,
        k,
        out
    );
    if r != e::FALSE
        && let Some(d) = display::get(d)
    {
        // SAFETY: the driver successfully wrote this EGLint above.
        unsafe {
            match k as u32 {
                e::NATIVE_VISUAL_ID => *out = visual(&d, c) as _,
                e::SURFACE_TYPE => {
                    *out &= !(e::PIXMAP_BIT as i32);
                    if visual(&d, c) == 0 {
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
    let Some(display) = display::get(d) else {
        return call!(ChooseConfig, e::FALSE, d, a, out, capacity, count);
    };
    let raw = target!(d, ptr::null(), &[], e::FALSE);
    let mut attrs = Vec::new();
    let mut surface = e::WINDOW_BIT as i32;
    let mut native_visual = 0;
    let mut at = a;
    // SAFETY: eglChooseConfig takes pairs terminated by EGL_NONE.
    unsafe {
        while !at.is_null() && *at != e::NONE as i32 {
            let (k, v) = (*at, *at.add(1));
            at = at.add(2);
            if k == e::NATIVE_VISUAL_ID as i32 {
                native_visual = v;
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
        let v = visual(&display, c);
        (surface == e::DONT_CARE
            || surface & e::PIXMAP_BIT as i32 == 0
                && (surface & e::WINDOW_BIT as i32 == 0 || v != 0))
            && (native_visual == 0 || native_visual == e::DONT_CARE || native_visual == v as i32)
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
