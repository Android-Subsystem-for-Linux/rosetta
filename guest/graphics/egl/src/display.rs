use crate::{
    backend,
    bridge::ffi,
    egl::{self as e, types::*},
    window::Window,
};
use cxx::{SharedPtr, UniquePtr};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    ffi::c_void,
    ptr,
    sync::{Arc, LazyLock, Mutex, MutexGuard},
};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Platform {
    Default,
    Wayland,
    Device,
    Gbm,
    Surfaceless,
    Probe,
}

pub struct ImportedImage {
    _resource: SharedPtr<ffi::VirtGpuResource>,
    _native: UniquePtr<ffi::EmulatedAHardwareBuffer>,
}

// SAFETY: `ImportedImage` ownership stays inside `REG`'s mutex and is only dropped on image
// destruction or display termination.
unsafe impl Send for ImportedImage {}

impl ImportedImage {
    pub fn new(
        resource: SharedPtr<ffi::VirtGpuResource>,
        native: UniquePtr<ffi::EmulatedAHardwareBuffer>,
    ) -> Self {
        Self {
            _resource: resource,
            _native: native,
        }
    }
}

pub struct Display {
    pub raw: usize,
    pub platform: Platform,
    pub wl_display: usize,
}

struct Entry {
    display: Arc<Display>,
    contexts: HashSet<usize>,
    surfaces: HashSet<usize>,
    images: HashMap<usize, ImportedImage>,
    syncs: HashSet<usize>,
    initialized: bool,
}

#[derive(Default)]
struct Registry {
    by_native: HashMap<(Platform, usize), usize>,
    by_handle: HashMap<usize, Entry>,
    windows: HashMap<usize, Arc<Mutex<Window>>>,
}

static REG: LazyLock<Mutex<Registry>> = LazyLock::new(|| Mutex::new(Registry::default()));
static LIFECYCLE_LOCK: Mutex<()> = Mutex::new(());

fn lock_reg() -> MutexGuard<'static, Registry> {
    asl_foundation::sync::lock_unpoison(&REG)
}

#[derive(Default)]
pub struct Binding {
    pub display: usize,
    context: usize,
    surfaces: [usize; 2],
    pub draw: Option<Arc<Mutex<Window>>>,
    // A separately bound read surface survives eglDestroySurface until unbind.
    read: Option<Arc<Mutex<Window>>>,
}

impl Binding {
    pub fn context(&self) -> usize {
        self.context
    }

    pub fn draw_surface(&self) -> usize {
        self.surfaces[0]
    }

    pub fn read_surface(&self) -> usize {
        self.surfaces[1]
    }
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
    lock_reg()
        .target(d, ctx, surfaces)
        .inspect_err(|&e| backend::error(e))
        .ok()
}

pub fn require_initialized(d: EGLDisplay) -> Option<Arc<Display>> {
    let reg = lock_reg();
    let Some(entry) = reg.by_handle.get(&(d as usize)) else {
        drop(reg);
        backend::error(e::BAD_DISPLAY);
        return None;
    };
    if !entry.initialized {
        drop(reg);
        backend::error(e::NOT_INITIALIZED);
        return None;
    }
    Some(Arc::clone(&entry.display))
}

pub fn logical_target(d: EGLDisplay) -> Result<Option<Arc<Display>>, ()> {
    let reg = lock_reg();
    let Some(entry) = reg.by_handle.get(&(d as usize)) else {
        return Ok(None);
    };
    if !entry.initialized {
        drop(reg);
        backend::error(e::NOT_INITIALIZED);
        return Err(());
    }
    Ok(Some(Arc::clone(&entry.display)))
}

pub type WindowTarget = (EGLDisplay, bool, Option<Arc<Mutex<Window>>>);

pub fn target_with_window(d: EGLDisplay, s: EGLSurface) -> Option<WindowTarget> {
    let reg = lock_reg();
    let is_logical = reg.by_handle.contains_key(&(d as usize));
    let raw_dpy = match reg.target(d, ptr::null(), &[s]) {
        Ok(raw_dpy) => raw_dpy,
        Err(err) => {
            drop(reg);
            backend::error(err);
            return None;
        }
    };
    let window = reg.windows.get(&(s as usize)).cloned();
    Some((raw_dpy, is_logical, window))
}

impl Binding {
    pub fn prepare(
        d: EGLDisplay,
        ctx: EGLContext,
        draw: EGLSurface,
        read: EGLSurface,
    ) -> Option<(EGLDisplay, Self)> {
        if ctx.is_null() {
            if !draw.is_null() || !read.is_null() {
                backend::error(e::BAD_MATCH);
                return None;
            }
            let reg = lock_reg();
            let raw_dpy = match reg.by_handle.get(&(d as usize)) {
                Some(entry) if !entry.initialized => {
                    drop(reg);
                    backend::error(e::NOT_INITIALIZED);
                    return None;
                }
                Some(entry) => entry.display.raw as EGLDisplay,
                None => d,
            };
            return Some((raw_dpy, Self::default()));
        }
        let reg = lock_reg();
        let raw_dpy = reg
            .target(d, ctx, &[draw, read])
            .inspect_err(|&e| backend::error(e))
            .ok()?;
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
        Some((
            raw_dpy,
            Self {
                display: d as _,
                context: ctx as _,
                surfaces: [draw as _, read as _],
                draw: retained(draw),
                read: retained(read),
            },
        ))
    }
}

pub fn acquire(platform: Platform, native_id: *mut c_void) -> Result<EGLDisplay, u32> {
    let raw_get = backend::get()
        .and_then(|b| b.f.GetDisplay)
        .ok_or(e::NOT_INITIALIZED)?;
    // SAFETY: the gfxstream Linux guest accepts EGL_DEFAULT_DISPLAY.
    let raw = unsafe { raw_get(ptr::null_mut()) };
    if raw.is_null() {
        return Err(e::BAD_DISPLAY);
    }
    let id_key = native_id as usize;
    let key = (platform, id_key);
    let wl_display = match platform {
        Platform::Default | Platform::Wayland => id_key,
        Platform::Device | Platform::Gbm | Platform::Surfaceless | Platform::Probe => 0,
    };
    let mut reg = lock_reg();
    if let Some(&h) = reg.by_native.get(&key) {
        return Ok(h as _);
    }
    let d = Arc::new(Display {
        raw: raw as _,
        platform,
        wl_display,
    });
    let handle = Arc::as_ptr(&d) as usize;
    reg.by_native.insert(key, handle);
    reg.by_handle.insert(
        handle,
        Entry {
            display: d,
            initialized: false,
            contexts: HashSet::new(),
            surfaces: HashSet::new(),
            images: HashMap::new(),
            syncs: HashSet::new(),
        },
    );
    Ok(handle as _)
}

pub fn initialize(dpy: EGLDisplay, major: *mut i32, minor: *mut i32) -> EGLBoolean {
    let Some(f) = backend::get().and_then(|b| b.f.Initialize) else {
        return e::FALSE;
    };
    let _lifecycle = asl_foundation::sync::lock_unpoison(&LIFECYCLE_LOCK);
    let native = {
        let r = lock_reg();
        r.by_handle
            .get(&(dpy as usize))
            .map_or(dpy, |d| d.display.raw as _)
    };
    // SAFETY: the original arguments are EGL output pointers, native belongs to this backend.
    let result = unsafe { f(native, major, minor) };
    if result != e::FALSE {
        if let Some(d) = lock_reg().by_handle.get_mut(&(dpy as usize)) {
            d.initialized = true;
        }
        // SAFETY: caller supplies optional output pointers per eglInitialize contract.
        unsafe {
            if !major.is_null() {
                *major = 1;
            }
            if !minor.is_null() {
                *minor = 5;
            }
        }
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
    let _lifecycle = asl_foundation::sync::lock_unpoison(&LIFECYCLE_LOCK);
    let taken = {
        let mut r = lock_reg();
        let Some(d) = r.by_handle.get_mut(&(dpy as usize)) else {
            drop(r);
            // SAFETY: native EGL validates non-platform displays.
            return unsafe { term(dpy) };
        };
        if !d.initialized {
            backend::success();
            return e::TRUE;
        }
        let native = d.display.raw as EGLDisplay;
        let contexts = std::mem::take(&mut d.contexts);
        let surfaces = std::mem::take(&mut d.surfaces);
        let images = std::mem::take(&mut d.images);
        let syncs = std::mem::take(&mut d.syncs);
        d.initialized = false;
        let shared = r
            .by_handle
            .values()
            .any(|other| other.initialized && other.display.raw == native as usize);
        let detached_windows: Vec<_> = surfaces
            .iter()
            .filter_map(|s| r.windows.remove(s))
            .collect();
        (
            native,
            contexts,
            surfaces,
            images,
            syncs,
            shared,
            detached_windows,
        )
    };
    let (native, contexts, surfaces, images, syncs, shared, detached_windows) = taken;
    // SAFETY: each handle is registered at successful creation on this display.
    let ok = unsafe {
        // Destroy imported EGLImages before terminating or sharing the native display so
        // gfxstream releases native buffer references before `ImportedImage` drops.
        if let Some(destroy_img) = b.f.DestroyImageKHR {
            for &img in images.keys() {
                destroy_img(native, img as _);
            }
        }
        if shared {
            if let Some(destroy_sync) = b.f.DestroySyncKHR {
                for &sync in &syncs {
                    destroy_sync(native, sync as _);
                }
            }
            if let Some(destroy_surf) = b.f.DestroySurface {
                for &s in &surfaces {
                    destroy_surf(native, s as _);
                }
            }
            if let Some(destroy_ctx) = b.f.DestroyContext {
                for c in contexts {
                    destroy_ctx(native, c as _);
                }
            }
            backend::success();
            e::TRUE
        } else {
            term(native)
        }
    };
    drop(images);
    drop(detached_windows);
    ok
}

pub fn sync(d: EGLDisplay, s: EGLSync, add: bool) {
    if !s.is_null()
        && let Some(entry) = lock_reg().by_handle.get_mut(&(d as usize))
    {
        if add {
            entry.syncs.insert(s as usize);
        } else {
            entry.syncs.remove(&(s as usize));
        }
    }
}

pub fn insert_image(d: EGLDisplay, img: EGLImageKHR, owned: ImportedImage) {
    if !img.is_null()
        && let Some(entry) = lock_reg().by_handle.get_mut(&(d as usize))
    {
        entry.images.insert(img as usize, owned);
    }
}

pub fn remove_image(d: EGLDisplay, img: EGLImageKHR) {
    if !img.is_null()
        && let Some(entry) = lock_reg().by_handle.get_mut(&(d as usize))
    {
        entry.images.remove(&(img as usize));
    }
}

pub fn context(d: EGLDisplay, ctx: EGLContext, add: bool) {
    if !ctx.is_null()
        && let Some(entry) = lock_reg().by_handle.get_mut(&(d as usize))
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
    let mut reg = lock_reg();
    if let Some(entry) = reg.by_handle.get_mut(&(d as usize)) {
        entry.surfaces.insert(s as _);
    }
    if let Some(w) = window {
        reg.windows.insert(s as _, Arc::new(Mutex::new(w)));
    }
}

pub fn remove(d: EGLDisplay, s: EGLSurface) {
    let mut reg = lock_reg();
    if let Some(entry) = reg.by_handle.get_mut(&(d as usize)) {
        entry.surfaces.remove(&(s as usize));
    }
    reg.windows.remove(&(s as usize));
}
