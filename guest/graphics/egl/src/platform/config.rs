use super::*;
use crate::{
    bridge::sys,
    display::{Display, Platform},
    logic,
};

const _: () = {
    assert!(logic::DRM_FORMAT_ABGR8888 == sys::ASL_DRM_RGBA);
    assert!(logic::DRM_FORMAT_ARGB8888 == sys::ASL_DRM_BGRA);
    assert!(logic::DRM_FORMAT_XRGB8888 == sys::ASL_DRM_XRGB);
    assert!(logic::DRM_FORMAT_XBGR8888 == sys::ASL_DRM_XBGR);
    assert!(logic::DRM_FORMAT_ABGR2101010 == sys::ASL_DRM_ABGR2101010);
    assert!(logic::DRM_FORMAT_XBGR2101010 == sys::ASL_DRM_XBGR2101010);
    assert!(logic::DRM_FORMAT_ABGR16161616F == sys::ASL_DRM_ABGR16161616F);
};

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

fn gbm_visual_id(d: &Display, c: EGLConfig) -> Option<u32> {
    let r = attribute(d, c, e::RED_SIZE)?;
    let g = attribute(d, c, e::GREEN_SIZE)?;
    let b = attribute(d, c, e::BLUE_SIZE)?;
    let a = attribute(d, c, e::ALPHA_SIZE)?;
    logic::gbm_visual_id_for_rgba(r, g, b, a)
}

fn gbm_config_matches_visual(d: &Display, c: EGLConfig, visual: u32) -> bool {
    let (Some(r), Some(g), Some(b), Some(a)) = (
        attribute(d, c, e::RED_SIZE),
        attribute(d, c, e::GREEN_SIZE),
        attribute(d, c, e::BLUE_SIZE),
        attribute(d, c, e::ALPHA_SIZE),
    ) else {
        return false;
    };
    logic::gbm_visual_matches_rgba(visual, r, g, b, a)
}

fn supports_window(d: &Display, c: EGLConfig) -> bool {
    if d.platform == Platform::Gbm {
        gbm_visual_id(d, c).is_some()
    } else {
        supports_wayland_window(d, c)
    }
}

fn requests_desktop_gl(a: *const i32) -> bool {
    let mut found = false;
    // SAFETY: `a` is null or an EGL_NONE-terminated attribute list.
    let _ = unsafe {
        visit_attr_pairs(a, |k, v| {
            if (k == e::RENDERABLE_TYPE || k == e::CONFORMANT)
                && v != i64::from(e::DONT_CARE)
                && ((v as u32) & e::OPENGL_BIT) != 0
            {
                found = true;
                return Ok(ControlFlow::Break(()));
            }
            Ok(ControlFlow::Continue(()))
        })
    };
    found
}

pub unsafe fn GetConfigAttrib(d: EGLDisplay, c: EGLConfig, k: i32, out: *mut i32) -> EGLBoolean {
    if out.is_null() {
        backend::error(e::BAD_PARAMETER);
        return e::FALSE;
    }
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
                e::NATIVE_VISUAL_ID => {
                    *out = if d.platform == Platform::Gbm {
                        gbm_visual_id(&d, c).unwrap_or(0) as i32
                    } else {
                        0
                    };
                }
                e::MIN_SWAP_INTERVAL => *out = 0,
                e::SURFACE_TYPE => {
                    *out &= !(e::PIXMAP_BIT as i32);
                    if !supports_window(&d, c) {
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
        desktop_gl::active()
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
    let mut requested_visual: Option<u32> = None;
    // SAFETY: eglChooseConfig takes pairs terminated by EGL_NONE.
    if let Err(err) = unsafe {
        visit_attr_pairs(a, |k, v| {
            let v32 = v as i32;
            if k == e::NATIVE_VISUAL_ID {
                if v32 != 0 && v32 != e::DONT_CARE {
                    requested_visual = Some(v32 as u32);
                }
                return Ok(ControlFlow::Continue(()));
            }
            if k == e::SURFACE_TYPE {
                surface = v32;
            }
            attrs.extend([k as i32, v32]);
            Ok(ControlFlow::Continue(()))
        })
    } {
        backend::error(err);
        return e::FALSE;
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
        let visual_ok = match (display.platform, requested_visual) {
            (Platform::Gbm, Some(vis)) => gbm_config_matches_visual(&display, c, vis),
            _ => true,
        };
        visual_ok
            && (surface == e::DONT_CARE
                || (surface & e::PIXMAP_BIT as i32 == 0
                    && (surface & e::WINDOW_BIT as i32 == 0 || supports_window(&display, c))))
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
