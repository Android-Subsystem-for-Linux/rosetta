use crate::{
    backend,
    egl::{self as e, types::*},
    window::Window,
};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    ffi::{CStr, c_void},
    ptr,
    sync::{Arc, LazyLock, Mutex},
};
use x11_dl::xlib;
use x11rb::{connection::Connection, protocol::xproto};

pub struct Display {
    pub raw: usize,
    pub name: Option<String>,
    pub rgb: u32,
    pub rgba: u32,
}

struct Entry {
    display: Arc<Display>,
    contexts: HashSet<usize>,
    surfaces: HashSet<usize>,
    initialized: bool,
}

#[derive(Default)]
struct Registry {
    by_native: HashMap<(usize, Option<String>, i32), usize>,
    by_handle: HashMap<usize, Entry>,
    windows: HashMap<usize, Arc<Mutex<Window>>>,
}

static REG: LazyLock<Mutex<Registry>> = LazyLock::new(|| Mutex::new(Registry::default()));

#[derive(Default)]
pub struct Binding {
    pub display: usize,
    context: usize,
    surfaces: [usize; 2],
    pub draw: Option<Arc<Mutex<Window>>>,
    // A separately bound read surface survives eglDestroySurface until unbind.
    read: Option<Arc<Mutex<Window>>>,
}
struct ThreadBinding(RefCell<Binding>);

impl ThreadBinding {
    fn new() -> Self {
        if let Some(current) = backend::get().and_then(|b| b.f.GetCurrentContext) {
            // SAFETY: initialize the native thread state before registering our TLS
            // destructor, so the provider remains live while we release its window.
            unsafe { current() };
        }
        Self(RefCell::default())
    }
}

impl Drop for ThreadBinding {
    fn drop(&mut self) {
        let binding = self.0.get_mut();
        if (binding.draw.is_some() || binding.read.is_some())
            && let Some(release) = backend::get().and_then(|b| b.f.ReleaseThread)
        {
            // SAFETY: these Arcs retain the native queue during deferred EGL destruction.
            unsafe { release() };
        }
    }
}

thread_local! {static CURRENT: ThreadBinding = ThreadBinding::new();}

pub fn current<R>(f: impl FnOnce(&Binding) -> R) -> R {
    CURRENT.with(|t| f(&t.0.borrow()))
}

pub fn set_current(binding: Binding) {
    CURRENT.with(|t| t.0.replace(binding));
}

pub fn get(handle: EGLDisplay) -> Option<Arc<Display>> {
    REG.lock()
        .unwrap()
        .by_handle
        .get(&(handle as usize))
        .map(|e| Arc::clone(&e.display))
}
pub fn raw(handle: EGLDisplay) -> EGLDisplay {
    get(handle).map_or(handle, |d| d.raw as _)
}

impl Registry {
    fn target(
        &self,
        d: EGLDisplay,
        ctx: EGLContext,
        surfaces: &[EGLSurface],
    ) -> Result<EGLDisplay, u32> {
        let Some(entry) = self.by_handle.get(&(d as usize)) else {
            return Ok(d);
        };
        if !entry.initialized {
            return Err(e::NOT_INITIALIZED);
        }
        if !ctx.is_null()
            && !entry.contexts.contains(&(ctx as usize))
            && !current(|old| old.display == d as usize && old.context == ctx as usize)
        {
            return Err(e::BAD_CONTEXT);
        }
        for &s in surfaces.iter().filter(|s| !s.is_null()) {
            if !entry.surfaces.contains(&(s as usize))
                && !current(|old| old.display == d as usize && old.surfaces.contains(&(s as usize)))
            {
                return Err(e::BAD_SURFACE);
            }
        }
        Ok(entry.display.raw as _)
    }
}

pub fn target(d: EGLDisplay, ctx: EGLContext, surfaces: &[EGLSurface]) -> Option<EGLDisplay> {
    REG.lock()
        .unwrap()
        .target(d, ctx, surfaces)
        .inspect_err(|&e| backend::error(e))
        .ok()
}

impl Binding {
    pub fn prepare(
        d: EGLDisplay,
        ctx: EGLContext,
        draw: EGLSurface,
        read: EGLSurface,
    ) -> Option<Self> {
        if ctx.is_null() {
            return Some(Self::default());
        }
        let reg = REG.lock().unwrap();
        reg.target(d, ctx, &[draw, read])
            .inspect_err(|&e| backend::error(e))
            .ok()?;
        // Pin before eglMakeCurrent. A concurrent destroy can retire the public
        // name while EGL retains the newly current native window on this thread.
        let retained = |s: EGLSurface| {
            reg.windows.get(&(s as usize)).cloned().or_else(|| {
                current(|old| {
                    if old.display != d as usize {
                        return None;
                    }
                    if old.surfaces[0] == s as usize {
                        old.draw.clone()
                    } else if old.surfaces[1] == s as usize {
                        old.read.clone()
                    } else {
                        None
                    }
                })
            })
        };
        Some(Self {
            display: d as _,
            context: ctx as _,
            surfaces: [draw as _, read as _],
            draw: retained(draw),
            read: retained(read),
        })
    }
}

pub fn acquire(native: *mut c_void, screen: Option<i32>) -> Result<EGLDisplay, u32> {
    let raw_get = backend::get()
        .and_then(|b| b.f.GetDisplay)
        .ok_or(e::NOT_INITIALIZED)?;
    // SAFETY: the gfxstream Linux guest accepts EGL_DEFAULT_DISPLAY.
    let raw = unsafe { raw_get(ptr::null_mut()) };
    if raw.is_null() {
        return Err(e::BAD_DISPLAY);
    }
    let (name, requested) = if native.is_null() {
        (std::env::var("DISPLAY").ok(), screen)
    } else {
        let x = xlib::Xlib::open().map_err(|_| e::BAD_DISPLAY)?;
        // SAFETY: for EGL's declared X11 platform native is an open Xlib Display.
        unsafe {
            (
                Some(
                    CStr::from_ptr((x.XDisplayString)(native.cast()))
                        .to_str()
                        .map_err(|_| e::BAD_DISPLAY)?
                        .to_owned(),
                ),
                Some(screen.unwrap_or_else(|| (x.XDefaultScreen)(native.cast()))),
            )
        }
    };
    let key = (native as usize, name.clone(), requested.unwrap_or(-1));
    let mut reg = REG.lock().unwrap();
    if let Some(&h) = reg.by_native.get(&key) {
        return Ok(h as _);
    }
    let (rgb, rgba, number) = if let Some(name) = &name {
        let (c, default) = x11rb::connect(Some(name)).map_err(|_| e::BAD_DISPLAY)?;
        let number = requested.map_or(default, |n| n as usize);
        let s = c.setup().roots.get(number).ok_or(e::BAD_ATTRIBUTE)?;
        let visual = |depth| {
            s.allowed_depths
                .iter()
                .filter(|d| d.depth == depth)
                .flat_map(|d| &d.visuals)
                .filter(|v| {
                    v.class == xproto::VisualClass::TRUE_COLOR
                        && (v.red_mask, v.green_mask, v.blue_mask) == (0xff0000, 0xff00, 0xff)
                })
                .min_by_key(|v| v.visual_id != s.root_visual)
                .map_or(0, |v| v.visual_id)
        };
        (visual(24), visual(32), number as i32)
    } else {
        if screen.is_some() {
            return Err(e::BAD_ATTRIBUTE);
        }
        (0, 0, -1)
    };
    let canonical = (native as usize, name.clone(), number);
    if let Some(&h) = reg.by_native.get(&canonical) {
        reg.by_native.insert(key, h);
        return Ok(h as _);
    }
    let d = Arc::new(Display {
        raw: raw as _,
        name,
        rgb,
        rgba,
    });
    let handle = Arc::as_ptr(&d) as usize;
    if key != canonical {
        reg.by_native.insert(key, handle);
    }
    reg.by_native.insert(canonical, handle);
    reg.by_handle.insert(
        handle,
        Entry {
            display: d,
            initialized: false,
            contexts: HashSet::new(),
            surfaces: HashSet::new(),
        },
    );
    Ok(handle as _)
}

pub fn initialize(dpy: EGLDisplay, major: *mut i32, minor: *mut i32) -> EGLBoolean {
    let Some(f) = backend::get().and_then(|b| b.f.Initialize) else {
        return e::FALSE;
    };
    let mut r = REG.lock().unwrap();
    let d = r.by_handle.get_mut(&(dpy as usize));
    let native = d.as_ref().map_or(dpy, |d| d.display.raw as _);
    // SAFETY: the original arguments are EGL output pointers, native belongs to this backend.
    let result = unsafe { f(native, major, minor) };
    if result != e::FALSE
        && let Some(d) = d
    {
        d.initialized = true;
    }
    result
}

pub fn terminate(dpy: EGLDisplay) -> EGLBoolean {
    let Some(b) = backend::get() else {
        return e::FALSE;
    };
    let Some(term) = b.f.Terminate else {
        return e::FALSE;
    };
    let mut r = REG.lock().unwrap();
    let Some(d) = r.by_handle.get_mut(&(dpy as usize)) else {
        // SAFETY: native EGL validates non-platform displays.
        return unsafe { term(dpy) };
    };
    if !d.initialized {
        return e::TRUE;
    }
    let native = d.display.raw as EGLDisplay;
    let contexts = std::mem::take(&mut d.contexts);
    let surfaces = std::mem::take(&mut d.surfaces);
    d.initialized = false;
    let shared = r
        .by_handle
        .values()
        .any(|other| other.initialized && other.display.raw == native as usize);
    // SAFETY: each handle is registered at successful creation on this display. EGL
    // retains current objects until unbind. Other logical displays keep their resources.
    let ok = unsafe {
        if shared {
            for &s in &surfaces {
                b.f.DestroySurface.unwrap()(native, s as _);
            }
            for c in contexts {
                b.f.DestroyContext.unwrap()(native, c as _);
            }
            e::TRUE
        } else {
            term(native)
        }
    };
    for s in surfaces {
        r.windows.remove(&s);
    }
    ok
}

pub fn context(d: EGLDisplay, ctx: EGLContext, add: bool) {
    if !ctx.is_null()
        && let Some(entry) = REG.lock().unwrap().by_handle.get_mut(&(d as usize))
    {
        if add {
            entry.contexts.insert(ctx as _);
        } else {
            entry.contexts.remove(&(ctx as usize));
        }
    }
}
pub fn surface(d: EGLDisplay, s: EGLSurface, window: Option<Window>) {
    if s.is_null() {
        return;
    }
    let mut reg = REG.lock().unwrap();
    if let Some(entry) = reg.by_handle.get_mut(&(d as usize)) {
        entry.surfaces.insert(s as _);
    }
    if let Some(w) = window {
        reg.windows.insert(s as _, Arc::new(Mutex::new(w)));
    }
}
pub fn remove(d: EGLDisplay, s: EGLSurface) {
    let mut reg = REG.lock().unwrap();
    if let Some(entry) = reg.by_handle.get_mut(&(d as usize)) {
        entry.surfaces.remove(&(s as usize));
    }
    reg.windows.remove(&(s as usize));
}
pub fn window(s: EGLSurface) -> Option<Arc<Mutex<Window>>> {
    REG.lock().unwrap().windows.get(&(s as usize)).cloned()
}
