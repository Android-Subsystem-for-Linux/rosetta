use crate::{
    backend,
    egl::types::{EGLBoolean, EGLConfig, EGLContext, EGLDisplay, EGLSurface, EGLenum, EGLint},
};
use std::{
    cell::Cell,
    ffi::{CString, c_char, c_void},
    os::unix::ffi::OsStrExt,
    ptr,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicPtr, Ordering},
    },
};

#[repr(C)]
pub(crate) struct MgEglDispatch {
    pub get_error: unsafe extern "C" fn() -> EGLint,
    pub initialize: unsafe extern "C" fn(EGLDisplay, *mut EGLint, *mut EGLint) -> EGLBoolean,
    pub terminate: unsafe extern "C" fn(EGLDisplay) -> EGLBoolean,
    pub query_string: unsafe extern "C" fn(EGLDisplay, EGLint) -> *const c_char,
    pub choose_config: unsafe extern "C" fn(
        EGLDisplay,
        *const EGLint,
        *mut EGLConfig,
        EGLint,
        *mut EGLint,
    ) -> EGLBoolean,
    pub get_config_attrib:
        unsafe extern "C" fn(EGLDisplay, EGLConfig, EGLint, *mut EGLint) -> EGLBoolean,
    pub bind_api: unsafe extern "C" fn(EGLenum) -> EGLBoolean,
    pub query_api: unsafe extern "C" fn() -> EGLenum,
    pub release_thread: unsafe extern "C" fn() -> EGLBoolean,
    pub create_context:
        unsafe extern "C" fn(EGLDisplay, EGLConfig, EGLContext, *const EGLint) -> EGLContext,
    pub destroy_context: unsafe extern "C" fn(EGLDisplay, EGLContext) -> EGLBoolean,
    pub make_current:
        unsafe extern "C" fn(EGLDisplay, EGLSurface, EGLSurface, EGLContext) -> EGLBoolean,
    pub query_context:
        unsafe extern "C" fn(EGLDisplay, EGLContext, EGLint, *mut EGLint) -> EGLBoolean,
    pub swap_buffers: unsafe extern "C" fn(EGLDisplay, EGLSurface) -> EGLBoolean,
    pub swap_buffers_with_damage_khr:
        unsafe extern "C" fn(EGLDisplay, EGLSurface, *mut EGLint, EGLint) -> EGLBoolean,
    pub swap_buffers_with_damage_ext:
        unsafe extern "C" fn(EGLDisplay, EGLSurface, *mut EGLint, EGLint) -> EGLBoolean,
    pub glx_get_proc_address: unsafe extern "C" fn(*const c_char) -> *mut c_void,
}

type DispatchQueryFn = unsafe extern "C" fn() -> *const MgEglDispatch;

static CACHED: AtomicPtr<MgEglDispatch> = AtomicPtr::new(ptr::null_mut());
static LOAD_LOCK: Mutex<()> = Mutex::new(());

thread_local! {
    static IN_MG: Cell<bool> = const { Cell::new(false) };
    static IN_MG_INIT: Cell<bool> = const { Cell::new(false) };
}

struct Guard(bool);

impl Drop for Guard {
    fn drop(&mut self) {
        IN_MG.set(self.0);
    }
}

struct InitGuard(bool);

impl Drop for InitGuard {
    fn drop(&mut self) {
        IN_MG_INIT.set(self.0);
    }
}

pub(crate) fn in_init() -> bool {
    IN_MG_INIT.get()
}

pub(crate) fn enter<R>(
    d: &'static MgEglDispatch,
    f: impl FnOnce(&'static MgEglDispatch) -> R,
) -> R {
    let prev = IN_MG.replace(true);
    let _guard = Guard(prev);
    f(d)
}

unsafe fn query_handle(handle: *mut c_void) -> Option<&'static MgEglDispatch> {
    if handle.is_null() {
        return None;
    }
    // SAFETY: `handle` is a live dlopen handle for `libmobileglues.so`.
    let sym = unsafe { libc::dlsym(handle, c"mg_egl_dispatch".as_ptr()) };
    if sym.is_null() {
        return None;
    }
    // SAFETY: `mg_egl_dispatch` in `libmobileglues.so` matches `DispatchQueryFn`.
    let query: DispatchQueryFn = unsafe { std::mem::transmute(sym) };
    // Run `mg_egl_dispatch()` (which triggers lazy `mg_ensure_init()` -> `init_target_egl()`)
    // with `IN_MG` and `IN_MG_INIT` active so internal bootstrap EGL calls go straight to the
    // native provider on an isolated probe display handle without terminating the app's display.
    let prev = IN_MG.replace(true);
    let _guard = Guard(prev);
    let prev_init = IN_MG_INIT.replace(true);
    let _init_guard = InitGuard(prev_init);
    // SAFETY: `mg_egl_dispatch` returns either null (still initializing) or a static table.
    let ptr = unsafe { query() };
    if ptr.is_null() {
        return None;
    }
    // SAFETY: non-null pointer references static storage inside `libmobileglues.so`.
    let table = unsafe { &*ptr };
    CACHED.store(ptr.cast_mut(), Ordering::Release);
    Some(table)
}

/// Reports whether the packaged `libmobileglues.so` desktop OpenGL layer is present on disk
/// without loading or initializing it.
pub(crate) fn is_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE
        .get_or_init(|| backend::library_path("libmobileglues.so").is_ok_and(|path| path.exists()))
}

/// Fast-path check for the already-activated MobileGlues EGL dispatch table (zero syscalls).
/// Returns `None` until an application explicitly requests Desktop OpenGL (`EGL_OPENGL_API`
/// or `EGL_OPENGL_BIT`), or when the current thread is already re-entering from MobileGlues.
pub(crate) fn active() -> Option<&'static MgEglDispatch> {
    if IN_MG.get() {
        return None;
    }
    let cached = CACHED.load(Ordering::Acquire);
    if !cached.is_null() {
        // SAFETY: `CACHED` only stores validated static `MgEglDispatch` pointers.
        return Some(unsafe { &*cached });
    }
    None
}

/// Lazily loads and initializes `libmobileglues.so` (with `RTLD_LOCAL` to keep global `gl*`
/// symbols isolated) when an application explicitly requests Desktop OpenGL
/// (`EGL_OPENGL_API` / `EGL_OPENGL_BIT`). Passive `DT_NEEDED: libGL.so.1` dependencies in
/// pure-GLES applications never activate this path.
pub(crate) fn ensure() -> Option<&'static MgEglDispatch> {
    if IN_MG.get() {
        return None;
    }
    if let Some(d) = active() {
        return Some(d);
    }
    let _lock = backend::lock_unpoisoned(&LOAD_LOCK);
    if let Some(d) = active() {
        return Some(d);
    }
    let path = backend::library_path("libmobileglues.so").ok()?;
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: loads the packaged `libmobileglues.so` into a local namespace and keeps it resident.
    let handle = unsafe { libc::dlopen(c_path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if handle.is_null() {
        return None;
    }
    // SAFETY: `handle` remains resident for the lifetime of the process.
    unsafe { query_handle(handle) }
}
