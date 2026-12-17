#![allow(non_snake_case, reason = "handlers follow the Khronos EGL registry")]
use crate::{
    backend, desktop_gl,
    display::{self, Platform},
    egl::{self as e, types::*},
};
use std::{
    ffi::{CStr, c_char, c_void},
    ops::ControlFlow,
    ptr,
};

const EGL_DRM_MASTER_FD_EXT: u32 = 0x333C;
const CLIENT_EXTENSIONS: &CStr = c"EGL_EXT_client_extensions EGL_EXT_platform_base EGL_EXT_platform_wayland EGL_KHR_platform_wayland EGL_EXT_platform_device EGL_MESA_platform_gbm EGL_KHR_platform_gbm EGL_MESA_platform_surfaceless EGL_EXT_device_base EGL_EXT_device_enumeration EGL_EXT_device_query EGL_KHR_client_get_all_proc_addresses";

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
mod device;
pub use device::*;
mod image;
pub use image::*;
mod sync;
pub use sync::*;

pub(super) unsafe fn visit_attr_pairs<T: Copy + TryInto<i64>>(
    mut attrs: *const T,
    mut f: impl FnMut(u32, i64) -> Result<ControlFlow<()>, u32>,
) -> Result<(), u32> {
    // SAFETY: caller supplies null or a valid `EGL_NONE`-terminated attribute pair list.
    unsafe {
        while !attrs.is_null() {
            let k = (*attrs).try_into().map_err(|_| e::BAD_ATTRIBUTE)?;
            if k == i64::from(e::NONE) {
                break;
            }
            let key = u32::try_from(k).map_err(|_| e::BAD_ATTRIBUTE)?;
            let val = (*attrs.add(1)).try_into().map_err(|_| e::BAD_ATTRIBUTE)?;
            if f(key, val)?.is_break() {
                break;
            }
            attrs = attrs.add(2);
        }
    }
    Ok(())
}

pub(super) unsafe fn collect_attr_pairs<T: Copy + TryInto<i64>>(
    attrs: *const T,
) -> Result<Vec<(u32, i64)>, u32> {
    let mut pairs = Vec::new();
    // SAFETY: forwards caller's `EGL_NONE`-terminated attribute pair list contract.
    unsafe {
        visit_attr_pairs(attrs, |k, v| {
            pairs.push((k, v));
            Ok(ControlFlow::Continue(()))
        })?;
    }
    Ok(pairs)
}

pub unsafe fn GetDisplay(id: EGLNativeDisplayType) -> EGLDisplay {
    let platform = if desktop_gl::in_init() {
        Platform::Probe
    } else {
        Platform::Default
    };
    display::acquire(platform, id).unwrap_or_else(|error| {
        backend::error(error);
        ptr::null()
    })
}

unsafe fn platform_display<T: Copy + TryInto<i64>>(
    platform: EGLenum,
    id: *mut c_void,
    attrs: *const T,
) -> EGLDisplay {
    let kind = match platform {
        e::PLATFORM_WAYLAND_KHR => Platform::Wayland,
        e::PLATFORM_DEVICE_EXT => {
            if !device::is_valid_device(id.cast()) {
                backend::error(e::BAD_PARAMETER);
                return ptr::null();
            }
            Platform::Device
        }
        e::PLATFORM_GBM_KHR => Platform::Gbm,
        e::PLATFORM_SURFACELESS_MESA => Platform::Surfaceless,
        _ => {
            backend::error(e::BAD_PARAMETER);
            return ptr::null();
        }
    };
    // SAFETY: EGL platform attribute lists are key-value pairs terminated by EGL_NONE.
    if let Err(err) = unsafe {
        visit_attr_pairs(attrs, |key, _| {
            if kind == Platform::Device && key == EGL_DRM_MASTER_FD_EXT {
                Ok(ControlFlow::Continue(()))
            } else {
                Err(e::BAD_ATTRIBUTE)
            }
        })
    } {
        backend::error(err);
        return ptr::null();
    }
    display::acquire(kind, id).unwrap_or_else(|error| {
        backend::error(error);
        ptr::null()
    })
}

pub unsafe fn GetPlatformDisplay(p: EGLenum, id: *mut c_void, a: *const EGLAttrib) -> EGLDisplay {
    // SAFETY: EGL 1.5 supplies an EGLAttrib list.
    unsafe { platform_display(p, id, a) }
}

pub unsafe fn GetPlatformDisplayEXT(p: EGLenum, id: *mut c_void, a: *const EGLint) -> EGLDisplay {
    // SAFETY: EXT_platform_base supplies an EGLint list.
    unsafe { platform_display(p, id, a) }
}

pub unsafe fn GetProcAddress(p: *const c_char) -> __eglMustCastToProperFunctionPointerType {
    if p.is_null() {
        backend::success();
        return ptr::null_mut();
    }
    // SAFETY: EGL takes a NUL-terminated command name.
    let name = unsafe { CStr::from_ptr(p) };
    if name.to_bytes().starts_with(b"egl") {
        backend::success();
        return e::exported(name.to_bytes()).cast();
    }
    if name.to_bytes().starts_with(b"gl") {
        let mg = desktop_gl::active();
        if let Some(mg) = mg {
            let api = desktop_gl::enter(mg, |d| {
                // SAFETY: `mg_egl_dispatch::query_api` takes no pointers.
                unsafe { (d.query_api)() }
            });
            if api == e::OPENGL_API {
                backend::success();
                // SAFETY: `p` is a valid NUL-terminated GL proc name.
                return unsafe { (mg.glx_get_proc_address)(p) }.cast();
            }
        }
        if matches!(
            name.to_bytes(),
            b"glGetString" | b"glGetStringi" | b"glGetIntegerv"
        ) && let Some(gles) = backend::get().and_then(|b| b.gles_proc(name))
        {
            backend::success();
            return gles.cast();
        }
        let native = call!(GetProcAddress, ptr::null_mut(), p);
        if !native.is_null() {
            return native;
        }
        if let Some(gles) = backend::get().and_then(|b| b.gles_proc(name)) {
            backend::success();
            return gles.cast();
        }
        if let Some(mg) = mg {
            backend::success();
            // SAFETY: fallback for desktop-GL loaders probing GL procs before eglBindAPI(OPENGL).
            return unsafe { (mg.glx_get_proc_address)(p) }.cast();
        }
        backend::success();
        return ptr::null_mut();
    }
    call!(GetProcAddress, ptr::null_mut(), p)
}

pub unsafe fn GetError() -> EGLint {
    if let Some(mg) = desktop_gl::active() {
        return desktop_gl::enter(mg, |d| {
            // SAFETY: `mg_egl_dispatch::get_error` takes no pointers.
            unsafe { (d.get_error)() }
        });
    }
    let ours = backend::take_error();
    let raw = call!(GetError, e::NOT_INITIALIZED as i32);
    ours.unwrap_or(raw)
}

pub unsafe fn QueryString(d: EGLDisplay, k: EGLint) -> *const c_char {
    if d.is_null() && k == e::EXTENSIONS as i32 {
        backend::success();
        return CLIENT_EXTENSIONS.as_ptr();
    }
    if let Some(mg) = desktop_gl::active() {
        return desktop_gl::enter(mg, |mg| {
            // SAFETY: delegates to MobileGlues which re-enters us with `IN_MG` set.
            unsafe { (mg.query_string)(d, k) }
        });
    }
    let raw_dpy = target!(d, ptr::null(), &[], ptr::null());
    let raw_str = call!(QueryString, ptr::null(), raw_dpy, k);
    if raw_str.is_null() {
        return raw_str;
    }
    if k == e::VERSION as i32 {
        return c"1.5".as_ptr();
    }
    if k == e::CLIENT_APIS as i32 && desktop_gl::is_available() {
        return c"OpenGL OpenGL_ES".as_ptr();
    }
    if k == e::EXTENSIONS as i32 {
        return device::augmented_display_extensions(d, raw_str);
    }
    raw_str
}

pub unsafe fn Initialize(d: EGLDisplay, major: *mut i32, minor: *mut i32) -> EGLBoolean {
    if let Some(mg) = desktop_gl::active() {
        return desktop_gl::enter(mg, |mg| {
            // SAFETY: caller supplies valid output pointers; MobileGlues re-enters with `IN_MG`.
            unsafe { (mg.initialize)(d, major, minor) }
        });
    }
    display::initialize(d, major, minor)
}

pub unsafe fn Terminate(d: EGLDisplay) -> EGLBoolean {
    if let Some(mg) = desktop_gl::active() {
        return desktop_gl::enter(mg, |mg| {
            // SAFETY: MobileGlues updates display refcounts and re-enters with `IN_MG`.
            unsafe { (mg.terminate)(d) }
        });
    }
    display::terminate(d)
}

pub unsafe fn BindAPI(api: EGLenum) -> EGLBoolean {
    if api == e::OPENGL_API {
        let Some(mg) = desktop_gl::ensure() else {
            backend::error(e::BAD_PARAMETER);
            return e::FALSE;
        };
        return desktop_gl::enter(mg, |mg| {
            // SAFETY: `mg_egl_dispatch::bind_api` takes a value enum.
            unsafe { (mg.bind_api)(api) }
        });
    }
    if let Some(mg) = desktop_gl::active() {
        return desktop_gl::enter(mg, |mg| {
            // SAFETY: `mg_egl_dispatch::bind_api` takes a value enum.
            unsafe { (mg.bind_api)(api) }
        });
    }
    call!(BindAPI, e::FALSE, api)
}

pub unsafe fn QueryAPI() -> EGLenum {
    if let Some(mg) = desktop_gl::active() {
        return desktop_gl::enter(mg, |mg| {
            // SAFETY: `mg_egl_dispatch::query_api` takes no pointers.
            unsafe { (mg.query_api)() }
        });
    }
    call!(QueryAPI, e::NONE)
}

pub unsafe fn QueryContext(
    d: EGLDisplay,
    ctx: EGLContext,
    attr: EGLint,
    value: *mut EGLint,
) -> EGLBoolean {
    if value.is_null() {
        backend::error(e::BAD_PARAMETER);
        return e::FALSE;
    }
    if let Some(mg) = desktop_gl::active() {
        return desktop_gl::enter(mg, |mg| {
            // SAFETY: caller supplies valid `value` pointer; MobileGlues re-enters with `IN_MG`.
            unsafe { (mg.query_context)(d, ctx, attr, value) }
        });
    }
    call!(
        QueryContext,
        e::FALSE,
        target!(d, ctx, &[], e::FALSE),
        ctx,
        attr,
        value
    )
}

const _: () = {
    assert!(crate::logic::EGL_NONE == e::NONE);
    assert!(crate::logic::EGL_BAD_ATTRIBUTE == e::BAD_ATTRIBUTE);
    assert!(crate::logic::EGL_BAD_MATCH == e::BAD_MATCH);
    assert!(crate::logic::EGL_BAD_PARAMETER == e::BAD_PARAMETER);
    assert!(crate::logic::EGL_GL_COLORSPACE == e::GL_COLORSPACE);
    assert!(crate::logic::EGL_GL_COLORSPACE_SRGB == e::GL_COLORSPACE_SRGB);
    assert!(crate::logic::EGL_GL_COLORSPACE_LINEAR == e::GL_COLORSPACE_LINEAR);
    assert!(crate::logic::EGL_RENDER_BUFFER == e::RENDER_BUFFER);
    assert!(crate::logic::EGL_BACK_BUFFER == e::BACK_BUFFER);
    assert!(crate::logic::EGL_SINGLE_BUFFER == e::SINGLE_BUFFER);
    assert!(crate::logic::EGL_SYNC_FENCE == e::SYNC_FENCE);
    assert!(crate::logic::EGL_SYNC_CL_EVENT == e::SYNC_CL_EVENT);
    assert!(crate::logic::EGL_SYNC_NATIVE_FENCE_ANDROID == e::SYNC_NATIVE_FENCE_ANDROID);
    assert!(crate::logic::EGL_SYNC_FLUSH_COMMANDS_BIT == e::SYNC_FLUSH_COMMANDS_BIT);
    assert!(crate::logic::EGL_CONTEXT_MAJOR_VERSION_KHR == e::CONTEXT_MAJOR_VERSION_KHR);
    assert!(crate::logic::EGL_CONTEXT_MINOR_VERSION_KHR == e::CONTEXT_MINOR_VERSION_KHR);
    assert!(crate::logic::EGL_CONTEXT_FLAGS_KHR == e::CONTEXT_FLAGS_KHR);
    assert!(crate::logic::EGL_CONTEXT_OPENGL_DEBUG == e::CONTEXT_OPENGL_DEBUG);
    assert!(
        crate::logic::EGL_CONTEXT_OPENGL_FORWARD_COMPATIBLE == e::CONTEXT_OPENGL_FORWARD_COMPATIBLE
    );
    assert!(crate::logic::EGL_CONTEXT_OPENGL_ROBUST_ACCESS == e::CONTEXT_OPENGL_ROBUST_ACCESS);
    assert!(
        crate::logic::EGL_CONTEXT_OPENGL_RESET_NOTIFICATION_STRATEGY
            == e::CONTEXT_OPENGL_RESET_NOTIFICATION_STRATEGY
    );
    assert!(crate::logic::EGL_NO_RESET_NOTIFICATION == e::NO_RESET_NOTIFICATION);
    assert!(crate::logic::EGL_LOSE_CONTEXT_ON_RESET == e::LOSE_CONTEXT_ON_RESET);
    assert!(crate::logic::EGL_CONTEXT_OPENGL_DEBUG_BIT_KHR == e::CONTEXT_OPENGL_DEBUG_BIT_KHR);
    assert!(
        crate::logic::EGL_CONTEXT_OPENGL_FORWARD_COMPATIBLE_BIT_KHR
            == e::CONTEXT_OPENGL_FORWARD_COMPATIBLE_BIT_KHR
    );
    assert!(
        crate::logic::EGL_CONTEXT_OPENGL_ROBUST_ACCESS_BIT_KHR
            == e::CONTEXT_OPENGL_ROBUST_ACCESS_BIT_KHR
    );
    assert!(crate::logic::EGL_CONTEXT_OPENGL_NO_ERROR_KHR == e::CONTEXT_OPENGL_NO_ERROR_KHR);
};

unsafe fn normalize_gles_context_attrs(a: *const i32) -> Result<(Vec<i32>, Option<usize>), u32> {
    let mut pairs = Vec::new();
    // SAFETY: `a` is either null or an EGL_NONE-terminated attribute list.
    unsafe {
        visit_attr_pairs(a, |k, v| {
            pairs.push((k, v as i32));
            Ok(ControlFlow::Continue(()))
        })?;
    }
    crate::logic::normalize_gles_context_attrs_pairs(&pairs)
}

pub unsafe fn CreateContext(
    d: EGLDisplay,
    c: EGLConfig,
    share: EGLContext,
    a: *const i32,
) -> EGLContext {
    if let Some(mg) = desktop_gl::active() {
        return desktop_gl::enter(mg, |mg| {
            // SAFETY: MobileGlues translates desktop GL context attrs and re-enters with `IN_MG`.
            unsafe { (mg.create_context)(d, c, share, a) }
        });
    }
    let raw = target!(d, share, &[], ptr::null());
    // SAFETY: `a` is an EGL_NONE-terminated attribute list (or null).
    let (mut normalized, major_idx) = match unsafe { normalize_gles_context_attrs(a) } {
        Ok(res) => res,
        Err(err) => {
            backend::error(err);
            return ptr::null();
        }
    };
    // GLES 3.0+ is strictly backwards compatible with GLES 2.0 and enables gfxstream's
    // GL_UNPACK_ROW_LENGTH / GL_UNPACK_SKIP_{ROWS,PIXELS} support (`GL_EXT_unpack_subimage`),
    // required by unmodified wlroots/weston/Xwayland GLES2 compositors.
    let mut ctx = ptr::null();
    if let Some(idx) = major_idx {
        normalized[idx] = 3;
        ctx = call!(
            CreateContext,
            ptr::null(),
            raw,
            c,
            share,
            normalized.as_ptr()
        );
        if ctx.is_null() {
            // Drain the failed GLES 3.0 upgrade attempt's error before retrying GLES 2.0.
            if let Some(get_err) = backend::get().and_then(|b| b.f.GetError) {
                // SAFETY: `eglGetError` takes no arguments and resets the thread-local error.
                unsafe { get_err() };
            }
            normalized[idx] = 2;
        }
    }
    if ctx.is_null() {
        ctx = call!(
            CreateContext,
            ptr::null(),
            raw,
            c,
            share,
            normalized.as_ptr()
        );
    }
    display::context(d, ctx, true);
    ctx
}

pub unsafe fn DestroyContext(d: EGLDisplay, c: EGLContext) -> EGLBoolean {
    if let Some(mg) = desktop_gl::active() {
        return desktop_gl::enter(mg, |mg| {
            // SAFETY: MobileGlues tracks context teardown and re-enters with `IN_MG`.
            unsafe { (mg.destroy_context)(d, c) }
        });
    }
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
    if let Some(mg) = desktop_gl::active() {
        return desktop_gl::enter(mg, |mg| {
            // SAFETY: MobileGlues updates current MGContext and re-enters with `IN_MG`.
            unsafe { (mg.make_current)(d, draw, read, c) }
        });
    }
    let Some((raw, binding)) = display::Binding::prepare(d, c, draw, read) else {
        return e::FALSE;
    };
    let r = call!(MakeCurrent, e::FALSE, raw, draw, read, c);
    if r != e::FALSE {
        display::set_current(binding);
    }
    r
}

pub unsafe fn GetCurrentDisplay() -> EGLDisplay {
    let current = display::current(|c| c.display);
    if current != 0 {
        backend::success();
        return current as _;
    }
    call!(GetCurrentDisplay, ptr::null())
}

pub unsafe fn GetCurrentSurface(readdraw: EGLint) -> EGLSurface {
    if readdraw != e::DRAW as EGLint && readdraw != e::READ as EGLint {
        backend::error(e::BAD_PARAMETER);
        return ptr::null();
    }
    if let Some(surface) = display::current(|c| {
        (c.display != 0).then(|| {
            if readdraw == e::DRAW as EGLint {
                c.draw_surface() as EGLSurface
            } else {
                c.read_surface() as EGLSurface
            }
        })
    }) {
        backend::success();
        return surface;
    }
    call!(GetCurrentSurface, ptr::null(), readdraw)
}

pub unsafe fn ReleaseThread() -> EGLBoolean {
    if let Some(mg) = desktop_gl::active() {
        return desktop_gl::enter(mg, |mg| {
            // SAFETY: MobileGlues clears TLS context state and re-enters with `IN_MG`.
            unsafe { (mg.release_thread)() }
        });
    }
    let r = call!(ReleaseThread, e::FALSE);
    if r != e::FALSE {
        display::set_current(display::Binding::default())
    }
    r
}
