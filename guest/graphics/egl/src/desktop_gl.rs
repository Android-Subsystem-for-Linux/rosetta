use crate::{
    backend,
    egl::types::{EGLBoolean, EGLConfig, EGLContext, EGLDisplay, EGLSurface, EGLenum, EGLint},
};
use libloading::os::unix::Library;
use std::{
    cell::Cell,
    ffi::{c_char, c_void},
    mem::{align_of, offset_of, size_of},
    ptr,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicPtr, Ordering},
    },
};

#[allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code,
    reason = "bindgen preserves the upstream C header layout and constants from mg_egl_dispatch.h"
)]
mod sys {
    include!(concat!(env!("OUT_DIR"), "/mg_egl_dispatch.rs"));
}

#[repr(C)]
pub(crate) struct MgEglDispatch {
    pub abi_version: u32,
    pub struct_size: u32,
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

const _: () = {
    assert!(size_of::<MgEglDispatch>() == size_of::<sys::MgEglDispatch>());
    assert!(align_of::<MgEglDispatch>() == align_of::<sys::MgEglDispatch>());
    assert!(offset_of!(MgEglDispatch, abi_version) == offset_of!(sys::MgEglDispatch, abi_version));
    assert!(offset_of!(MgEglDispatch, struct_size) == offset_of!(sys::MgEglDispatch, struct_size));
    assert!(offset_of!(MgEglDispatch, get_error) == offset_of!(sys::MgEglDispatch, eglGetError));
    assert!(offset_of!(MgEglDispatch, initialize) == offset_of!(sys::MgEglDispatch, eglInitialize));
    assert!(offset_of!(MgEglDispatch, terminate) == offset_of!(sys::MgEglDispatch, eglTerminate));
    assert!(
        offset_of!(MgEglDispatch, query_string) == offset_of!(sys::MgEglDispatch, eglQueryString)
    );
    assert!(
        offset_of!(MgEglDispatch, choose_config) == offset_of!(sys::MgEglDispatch, eglChooseConfig)
    );
    assert!(
        offset_of!(MgEglDispatch, get_config_attrib)
            == offset_of!(sys::MgEglDispatch, eglGetConfigAttrib)
    );
    assert!(offset_of!(MgEglDispatch, bind_api) == offset_of!(sys::MgEglDispatch, eglBindAPI));
    assert!(offset_of!(MgEglDispatch, query_api) == offset_of!(sys::MgEglDispatch, eglQueryAPI));
    assert!(
        offset_of!(MgEglDispatch, release_thread)
            == offset_of!(sys::MgEglDispatch, eglReleaseThread)
    );
    assert!(
        offset_of!(MgEglDispatch, create_context)
            == offset_of!(sys::MgEglDispatch, eglCreateContext)
    );
    assert!(
        offset_of!(MgEglDispatch, destroy_context)
            == offset_of!(sys::MgEglDispatch, eglDestroyContext)
    );
    assert!(
        offset_of!(MgEglDispatch, make_current) == offset_of!(sys::MgEglDispatch, eglMakeCurrent)
    );
    assert!(
        offset_of!(MgEglDispatch, query_context) == offset_of!(sys::MgEglDispatch, eglQueryContext)
    );
    assert!(
        offset_of!(MgEglDispatch, swap_buffers) == offset_of!(sys::MgEglDispatch, eglSwapBuffers)
    );
    assert!(
        offset_of!(MgEglDispatch, swap_buffers_with_damage_khr)
            == offset_of!(sys::MgEglDispatch, eglSwapBuffersWithDamageKHR)
    );
    assert!(
        offset_of!(MgEglDispatch, swap_buffers_with_damage_ext)
            == offset_of!(sys::MgEglDispatch, eglSwapBuffersWithDamageEXT)
    );
    assert!(
        offset_of!(MgEglDispatch, glx_get_proc_address)
            == offset_of!(sys::MgEglDispatch, glXGetProcAddress)
    );
};

type DispatchQueryFn = unsafe extern "C" fn() -> *const sys::MgEglDispatch;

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

fn query_library(lib: &Library) -> Option<&'static MgEglDispatch> {
    // SAFETY: `mg_egl_dispatch` in `libmobileglues.so` matches `DispatchQueryFn`.
    let query = unsafe { lib.get::<DispatchQueryFn>(c"mg_egl_dispatch") }.ok()?;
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
    // SAFETY: non-null pointer references static `struct MgEglDispatch` storage inside
    // `libmobileglues.so`; `sys::MgEglDispatch` models function pointers as `Option<fn>`
    // so reading header fields and checking non-null cannot trigger invalid-value UB.
    let raw = unsafe { &*ptr };
    if raw.abi_version != sys::MG_EGL_DISPATCH_ABI_VERSION
        || raw.struct_size as usize != size_of::<sys::MgEglDispatch>()
    {
        return None;
    }
    if raw.eglGetError.is_none()
        || raw.eglInitialize.is_none()
        || raw.eglTerminate.is_none()
        || raw.eglQueryString.is_none()
        || raw.eglChooseConfig.is_none()
        || raw.eglGetConfigAttrib.is_none()
        || raw.eglBindAPI.is_none()
        || raw.eglQueryAPI.is_none()
        || raw.eglReleaseThread.is_none()
        || raw.eglCreateContext.is_none()
        || raw.eglDestroyContext.is_none()
        || raw.eglMakeCurrent.is_none()
        || raw.eglQueryContext.is_none()
        || raw.eglSwapBuffers.is_none()
        || raw.eglSwapBuffersWithDamageKHR.is_none()
        || raw.eglSwapBuffersWithDamageEXT.is_none()
        || raw.glXGetProcAddress.is_none()
    {
        return None;
    }
    // SAFETY: compile-time assertions guarantee layout identity between `sys::MgEglDispatch`
    // and `MgEglDispatch`, and every function pointer field was verified non-null above.
    let table = unsafe { &*ptr.cast::<MgEglDispatch>() };
    CACHED.store(ptr.cast::<MgEglDispatch>().cast_mut(), Ordering::Release);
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
    let _lock = asl_foundation::sync::lock_unpoison(&LOAD_LOCK);
    if let Some(d) = active() {
        return Some(d);
    }
    let path = backend::library_path("libmobileglues.so").ok()?;
    // SAFETY: loads the packaged `libmobileglues.so` into a local namespace and keeps it resident.
    let lib = unsafe { Library::open(Some(&path), libc::RTLD_NOW | libc::RTLD_LOCAL) }.ok()?;
    let table = query_library(&lib);
    std::mem::forget(lib);
    table
}
