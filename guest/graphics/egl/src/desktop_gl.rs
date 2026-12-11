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
        Mutex,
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
}

struct Guard(bool);

impl Drop for Guard {
    fn drop(&mut self) {
        IN_MG.set(self.0);
    }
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

/// Fast-path check for the already-cached MobileGlues EGL dispatch table (zero syscalls).
/// Returns `None` if not yet cached or if the current thread is already re-entering from it.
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

/// Returns MobileGlues's EGL dispatch table if `libmobileglues.so` is already loaded in this
/// process and finished `proc_init()`, caching the non-null dispatch pointer on success.
/// Negative results are never cached because `proc_init()` or a deferred `dlopen("libGL.so")`
/// may publish the dispatch table later.
pub(crate) fn probe() -> Option<&'static MgEglDispatch> {
    if IN_MG.get() {
        return None;
    }
    if let Some(d) = active() {
        return Some(d);
    }
    // SAFETY: `RTLD_NOLOAD` queries already-loaded shared objects without loading or unloading.
    let handle = unsafe {
        libc::dlopen(
            c"libmobileglues.so".as_ptr(),
            libc::RTLD_NOLOAD | libc::RTLD_LAZY,
        )
    };
    if handle.is_null() {
        return None;
    }
    // SAFETY: `handle` is valid; decrement the refcount added by `RTLD_NOLOAD` after querying.
    let result = unsafe { query_handle(handle) };
    // SAFETY: balances the `RTLD_NOLOAD` reference while the library remains loaded by its owner.
    unsafe { libc::dlclose(handle) };
    result
}

/// Lazily loads `libmobileglues.so` (with `RTLD_LOCAL` to keep global `gl*` symbols isolated)
/// when an application explicitly requests Desktop OpenGL (`EGL_OPENGL_API` / `EGL_OPENGL_BIT`).
pub(crate) fn ensure() -> Option<&'static MgEglDispatch> {
    if IN_MG.get() {
        return None;
    }
    if let Some(d) = probe() {
        return Some(d);
    }
    let _lock = LOAD_LOCK.lock().unwrap();
    if let Some(d) = probe() {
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
