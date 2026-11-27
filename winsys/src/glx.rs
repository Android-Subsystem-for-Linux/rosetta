#![allow(
    non_snake_case,
    reason = "public handlers use Khronos GLX command names"
)]
mod config;
mod display;
mod drawable;

pub(crate) use config::{
    ChooseFBConfig, ChooseVisual, GetConfig, GetFBConfigAttrib, GetFBConfigs, GetVisualFromFBConfig,
};
pub(crate) use drawable::{
    CreateGLXPixmap, CreatePbuffer, CreatePixmap, CreateWindow, DestroyGLXPixmap, DestroyPbuffer,
    DestroyPixmap, DestroyWindow, GetSelectedEvent, QueryDrawable, SelectEvent, SwapBuffers,
    SwapIntervalEXT,
};

use crate::api::{egl as e, glx as x, glx::types::*};
use display::{Screen, X11, error, wire};
use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::{CStr, c_char},
    ptr,
    sync::{Arc, LazyLock, Mutex},
};

struct Context {
    screen: Arc<Screen>,
    index: usize,
}

static CONTEXTS: LazyLock<Mutex<HashMap<usize, Arc<Context>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

struct Current {
    display: usize,
    egl: usize,
    ctx: usize,
    draw: GLXDrawable,
    read: GLXDrawable,
}

thread_local! { static CURRENT: RefCell<Option<Current>> = const { RefCell::new(None) }; }

impl Current {
    fn get<T>(f: impl FnOnce(&Self) -> T) -> Option<T> {
        CURRENT.with_borrow(|b| {
            b.as_ref()
                .filter(|c| {
                    // SAFETY: EGL queries the binding on this thread and takes no arguments.
                    c.ctx == unsafe { e::eglGetCurrentContext() } as usize
                })
                .map(f)
        })
    }
}

unsafe fn pairs(mut list: *const i32) -> Vec<(i32, i32)> {
    let mut result = Vec::new();
    if !list.is_null() {
        // SAFETY: GLX attribute lists have pairs followed by a single None token.
        unsafe {
            while *list != 0 {
                result.push((*list, *list.add(1)));
                list = list.add(2)
            }
        }
    }
    result
}

fn record(dpy: *mut Display, ctx: GLXContext) -> Option<Arc<Context>> {
    CONTEXTS
        .lock()
        .unwrap()
        .get(&(ctx as usize))
        .filter(|c| c.screen.display == dpy as usize)
        .cloned()
}

fn desktop_context(
    screen: &Arc<Screen>,
    index: usize,
    share: GLXContext,
    direct: Bool,
    attrs: &[i32],
    op: u32,
) -> GLXContext {
    let dpy = screen.display as *mut Display;
    if direct == 0 {
        error(dpy, op, wire::BadMatch, false, 0);
        return ptr::null();
    }
    if !share.is_null() && record(dpy, share).is_none() {
        error(dpy, op, wire::GLXBadContext, true, share as _);
        return ptr::null();
    }
    let cfg = screen.configs[index].native;
    // SAFETY: the FBConfig and share context belong to this screen; attrs ends with EGL_NONE.
    let ctx = unsafe {
        let saved = e::eglQueryAPI();
        if e::eglBindAPI(e::OPENGL_API) == e::FALSE {
            return ptr::null();
        }
        let ctx = e::eglCreateContext(screen.egl as _, cfg as _, share, attrs.as_ptr());
        e::eglBindAPI(saved);
        ctx
    };
    if ctx.is_null() {
        error(dpy, op, wire::BadMatch, false, cfg as _);
        return ctx;
    }
    CONTEXTS.lock().unwrap().insert(
        ctx as usize,
        Arc::new(Context {
            screen: Arc::clone(screen),
            index,
        }),
    );
    ctx
}

pub(crate) unsafe fn CreateContext(
    dpy: *mut Display,
    visual: *mut XVisualInfo,
    share: GLXContext,
    direct: Bool,
) -> GLXContext {
    // SAFETY: GLX supplies a live visual record.
    let Some(v) = (unsafe { visual.as_ref() }) else {
        return ptr::null();
    };
    let Some(s) = Screen::get(dpy, v.screen) else {
        return ptr::null();
    };
    let Some((index, _)) = s.legacy_visual(v.visualid) else {
        error(
            dpy,
            wire::X_GLXCreateContext,
            wire::BadMatch,
            false,
            v.visualid,
        );
        return ptr::null();
    };
    desktop_context(
        &s,
        index,
        share,
        direct,
        &[e::NONE as _],
        wire::X_GLXCreateContext,
    )
}
pub(crate) unsafe fn CreateNewContext(
    dpy: *mut Display,
    config: GLXFBConfig,
    render: i32,
    share: GLXContext,
    direct: Bool,
) -> GLXContext {
    let op = wire::X_GLXCreateNewContext;
    let Some((s, i)) = Screen::from_config(dpy, config) else {
        error(dpy, op, wire::GLXBadFBConfig, true, config as _);
        return ptr::null();
    };
    if render != x::RGBA_TYPE as i32 {
        error(dpy, op, wire::BadMatch, false, render as _);
        return ptr::null();
    }
    desktop_context(&s, i, share, direct, &[e::NONE as _], op)
}
pub(crate) unsafe fn CreateContextAttribsARB(
    dpy: *mut Display,
    config: GLXFBConfig,
    share: GLXContext,
    direct: Bool,
    attrs: *const i32,
) -> GLXContext {
    let op = wire::X_GLXCreateContextAttribsARB;
    let Some((s, i)) = Screen::from_config(dpy, config) else {
        error(dpy, op, wire::GLXBadFBConfig, true, config as _);
        return ptr::null();
    };
    let mut native = Vec::new();
    // SAFETY: GLX_ARB_create_context uses a list of integer pairs.
    for (key, value) in unsafe { pairs(attrs) } {
        let k = match key as u32 {
            x::CONTEXT_MAJOR_VERSION_ARB => e::CONTEXT_MAJOR_VERSION,
            x::CONTEXT_MINOR_VERSION_ARB => e::CONTEXT_MINOR_VERSION,
            x::CONTEXT_FLAGS_ARB => e::CONTEXT_FLAGS_KHR,
            x::CONTEXT_PROFILE_MASK_ARB => e::CONTEXT_OPENGL_PROFILE_MASK,
            x::RENDER_TYPE if value == x::RGBA_TYPE as i32 => continue,
            _ => {
                error(dpy, op, wire::BadValue, false, key as _);
                return ptr::null();
            }
        };
        native.extend([k as i32, value]);
    }
    native.push(e::NONE as _);
    desktop_context(&s, i, share, direct, &native, op)
}
pub(crate) unsafe fn DestroyContext(dpy: *mut Display, ctx: GLXContext) {
    if let Some(c) = record(dpy, ctx) {
        // SAFETY: same registered EGL context retained by c.
        if unsafe { e::eglDestroyContext(c.screen.egl as _, ctx) } != e::FALSE {
            CONTEXTS.lock().unwrap().remove(&(ctx as usize));
        }
    } else {
        error(
            dpy,
            wire::X_GLXDestroyContext,
            wire::GLXBadContext,
            true,
            ctx as _,
        )
    }
}
pub(crate) unsafe fn IsDirect(dpy: *mut Display, ctx: GLXContext) -> Bool {
    if record(dpy, ctx).is_some() {
        1
    } else {
        error(
            dpy,
            wire::X_GLXIsDirect,
            wire::GLXBadContext,
            true,
            ctx as _,
        );
        0
    }
}
pub(crate) unsafe fn QueryContext(
    dpy: *mut Display,
    ctx: GLXContext,
    key: i32,
    out: *mut i32,
) -> i32 {
    let Some(o) = record(dpy, ctx) else {
        return x::BAD_CONTEXT as i32;
    };
    let value = match key as u32 {
        x::SCREEN => o.screen.number,
        x::RENDER_TYPE => x::RGBA_TYPE as i32,
        x::FBCONFIG_ID => o.screen.configs[o.index].id,
        _ => return x::BAD_ATTRIBUTE as i32,
    };
    // SAFETY: GLX supplies one output integer.
    unsafe { out.write(value) };
    0
}

fn bind(dpy: *mut Display, draw: GLXDrawable, read: GLXDrawable, ctx: GLXContext, op: u32) -> Bool {
    if ctx.is_null() {
        if draw != 0 || read != 0 {
            error(dpy, op, wire::BadMatch, false, draw);
            return 0;
        }
        let Some(old) = Current::get(|c| c.egl) else {
            return 1;
        };
        // SAFETY: EGL releases this thread's bound context and surfaces.
        if unsafe { e::eglMakeCurrent(old as _, ptr::null(), ptr::null(), ptr::null()) } == e::FALSE
        {
            return 0;
        }
        CURRENT.set(None);
        return 1;
    }
    let Some(c) = record(dpy, ctx) else {
        error(dpy, op, wire::GLXBadContext, true, ctx as _);
        return 0;
    };
    let s = &c.screen;
    let cfg = &s.configs[c.index];
    if (draw == 0) != (read == 0) {
        error(dpy, op, wire::BadMatch, false, draw);
        return 0;
    }
    let surfaces = if draw == 0 {
        None
    } else {
        let Some(write) = s.surface(draw, cfg) else {
            error(dpy, op, wire::GLXBadDrawable, true, draw);
            return 0;
        };
        let r = if read == draw {
            Arc::clone(&write)
        } else {
            let Some(r) = s.surface(read, cfg) else {
                error(dpy, op, wire::GLXBadDrawable, true, read);
                return 0;
            };
            r
        };
        Some((write, r))
    };
    let (w, r) = surfaces
        .as_ref()
        .map_or((0, 0), |(w, r)| (w.handle, r.handle));
    // SAFETY: screen, context, and both surfaces are retained through the native bind.
    if unsafe { e::eglMakeCurrent(s.egl as _, w as _, r as _, ctx) } == e::FALSE {
        // SAFETY: EGL error state is thread-local.
        let egl_error = unsafe { e::eglGetError() } as u32;
        error(
            dpy,
            op,
            if egl_error == e::BAD_ACCESS {
                wire::BadAccess
            } else {
                wire::BadMatch
            },
            false,
            draw,
        );
        return 0;
    }
    CURRENT.set(Some(Current {
        display: dpy as _,
        egl: s.egl,
        ctx: ctx as _,
        draw,
        read,
    }));
    if let Some((surface, _)) = surfaces {
        surface.apply_interval()
    }
    1
}
pub(crate) unsafe fn MakeCurrent(dpy: *mut Display, draw: GLXDrawable, ctx: GLXContext) -> Bool {
    bind(dpy, draw, draw, ctx, wire::X_GLXMakeCurrent)
}
pub(crate) unsafe fn MakeContextCurrent(
    dpy: *mut Display,
    draw: GLXDrawable,
    read: GLXDrawable,
    ctx: GLXContext,
) -> Bool {
    bind(dpy, draw, read, ctx, wire::X_GLXMakeContextCurrent)
}
pub(crate) unsafe fn GetCurrentContext() -> GLXContext {
    Current::get(|c| c.ctx as _).unwrap_or(ptr::null())
}
pub(crate) unsafe fn GetCurrentDisplay() -> *mut Display {
    Current::get(|c| c.display as _).unwrap_or(ptr::null_mut())
}
pub(crate) unsafe fn GetCurrentDrawable() -> GLXDrawable {
    Current::get(|c| c.draw).unwrap_or(0)
}
pub(crate) unsafe fn GetCurrentReadDrawable() -> GLXDrawable {
    Current::get(|c| c.read).unwrap_or(0)
}

const EXTENSIONS:&CStr=c"GLX_ARB_create_context GLX_ARB_create_context_profile GLX_ARB_get_proc_address GLX_ARB_multisample GLX_EXT_swap_control GLX_EXT_visual_info GLX_EXT_visual_rating";
fn string(key: i32) -> *const c_char {
    match key as u32 {
        x::VENDOR => c"winsys",
        x::VERSION => c"1.4 winsys",
        x::EXTENSIONS => EXTENSIONS,
        _ => return ptr::null(),
    }
    .as_ptr()
}
pub(crate) unsafe fn GetClientString(_dpy: *mut Display, key: i32) -> *const c_char {
    string(key)
}
pub(crate) unsafe fn QueryServerString(dpy: *mut Display, screen: i32, key: i32) -> *const c_char {
    Screen::get(dpy, screen).map_or(ptr::null(), |_| string(key))
}
pub(crate) unsafe fn QueryExtensionsString(dpy: *mut Display, screen: i32) -> *const c_char {
    Screen::get(dpy, screen).map_or(ptr::null(), |_| EXTENSIONS.as_ptr())
}
pub(crate) unsafe fn QueryExtension(
    dpy: *mut Display,
    error_base: *mut i32,
    event_base: *mut i32,
) -> Bool {
    let Some(x) = X11::get() else { return 0 };
    if dpy.is_null() {
        return 0;
    }
    let (mut opcode, mut event, mut err) = (0, 0, 0);
    // SAFETY: Xlib writes three integers. GLX permits the two user outputs to be null.
    unsafe {
        let ok = (x.api.XQueryExtension)(
            dpy.cast(),
            c"GLX".as_ptr(),
            &mut opcode,
            &mut event,
            &mut err,
        );
        if ok != 0 {
            if !error_base.is_null() {
                error_base.write(err)
            }
            if !event_base.is_null() {
                event_base.write(event)
            }
        }
        ok
    }
}
pub(crate) unsafe fn QueryVersion(dpy: *mut Display, major: *mut i32, minor: *mut i32) -> Bool {
    // SAFETY: dpy is supplied by GLX. Return the version of the local GLX implementation.
    unsafe {
        if QueryExtension(dpy, ptr::null_mut(), ptr::null_mut()) == 0 {
            return 0;
        }
        if !major.is_null() {
            major.write(1)
        }
        if !minor.is_null() {
            minor.write(4)
        }
    }
    1
}
pub(crate) unsafe fn GetProcAddress(name: *const u8) -> __GLXextFuncPtr {
    if name.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: GLX requires a NUL terminated function name.
    let name = unsafe { CStr::from_ptr(name.cast()) };
    if name.to_bytes().starts_with(b"glX") {
        return x::exported(name.to_bytes()).cast();
    }
    if !name.to_bytes().starts_with(b"gl") {
        return ptr::null_mut();
    }
    // SAFETY: MobileGlues resolves GL commands using its own dispatch policy.
    unsafe { e::eglGetProcAddress(name.as_ptr()) }.cast()
}
pub(crate) unsafe fn GetProcAddressARB(name: *const u8) -> __GLXextFuncPtr {
    // SAFETY: the two entry points have identical lookup semantics.
    unsafe { GetProcAddress(name) }
}
pub(crate) unsafe fn WaitGL() {
    if Current::get(|_| ()).is_some() {
        // SAFETY: calling thread has an EGL context for its GLX binding.
        unsafe { e::eglWaitClient() };
    }
}
pub(crate) unsafe fn WaitX() {
    if let Some(dpy) = Current::get(|c| c.display)
        && let Some(x) = X11::get()
    {
        // SAFETY: XSync drains preceding requests on this X display.
        unsafe {
            (x.api.XSync)(dpy as _, 0);
            e::eglWaitNative(e::CORE_NATIVE_ENGINE as _)
        };
    }
}

pub(crate) unsafe fn CopyContext(dpy: *mut Display, src: GLXContext, dst: GLXContext, mask: u64) {
    let op = wire::X_GLXCopyContext;
    let (Some(_), Some(_)) = (record(dpy, src), record(dpy, dst)) else {
        error(dpy, op, wire::GLXBadContext, true, 0);
        return;
    };
    if mask != 0 && src != dst {
        error(dpy, op, wire::BadMatch, false, dst as _);
    }
}

pub(crate) unsafe fn UseXFont(_font: Font, _first: i32, _count: i32, _base: i32) {
    if let Some(dpy) = Current::get(|c| c.display) {
        error(
            dpy as _,
            wire::X_GLXUseXFont,
            wire::GLXBadContextState,
            true,
            0,
        );
    }
}
