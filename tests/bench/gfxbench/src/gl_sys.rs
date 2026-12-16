//! Generated Khronos EGL / GLES / Desktop GL bindings loaded dynamically via `libloading`.

use libloading::Library;
use std::ffi::{CString, c_void};
use std::ptr;

#[allow(
    dead_code,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    unsafe_op_in_unsafe_fn,
    clippy::all,
    reason = "generated Khronos EGL bindings"
)]
pub mod egl {
    use std::ffi::c_void;
    pub type khronos_utime_nanoseconds_t = u64;
    pub type khronos_uint64_t = u64;
    pub type khronos_ssize_t = isize;
    pub type EGLint = i32;
    pub type EGLNativeDisplayType = *mut c_void;
    pub type EGLNativeWindowType = *mut c_void;
    pub type EGLNativePixmapType = *mut c_void;
    pub type NativeWindowType = EGLNativeWindowType;
    pub type NativePixmapType = EGLNativePixmapType;
    pub type NativeDisplayType = EGLNativeDisplayType;
    include!(concat!(env!("OUT_DIR"), "/egl_sys.rs"));
}

#[allow(
    dead_code,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    unsafe_op_in_unsafe_fn,
    clippy::all,
    reason = "generated Khronos GLES bindings"
)]
pub mod gles {
    include!(concat!(env!("OUT_DIR"), "/gles_sys.rs"));
}

#[cfg(target_os = "linux")]
#[allow(
    dead_code,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    unsafe_op_in_unsafe_fn,
    clippy::all,
    reason = "generated Khronos Desktop GL bindings"
)]
pub mod gl {
    include!(concat!(env!("OUT_DIR"), "/gl_sys.rs"));
}

pub struct LoadedEgl {
    _lib: Library,
    pub api: egl::Egl,
}

// SAFETY: `Library` and immutable function pointer tables are safe to share across threads.
unsafe impl Send for LoadedEgl {}
// SAFETY: `Egl` method pointers are immutable after `load_with`.
unsafe impl Sync for LoadedEgl {}

impl LoadedEgl {
    pub fn load() -> Result<Self, String> {
        let lib = open_any(&["libEGL.so.1", "libEGL.so"])?;
        let api = egl::Egl::load_with(|sym| resolve_symbol(&lib, None, sym));
        if !api.GetDisplay.is_loaded() || !api.Initialize.is_loaded() {
            return Err("libEGL missing core eglGetDisplay/eglInitialize symbols".to_string());
        }
        // Re-load extension entry points through `eglGetProcAddress` if not exported directly.
        let get_proc = |name: &str| -> *const c_void {
            let direct = resolve_symbol(&lib, None, name);
            if !direct.is_null() {
                return direct;
            }
            if !api.GetProcAddress.is_loaded() {
                return ptr::null();
            }
            let Ok(c_name) = CString::new(name) else {
                return ptr::null();
            };
            // SAFETY: `eglGetProcAddress` was verified loaded above and `c_name` is NUL-terminated.
            unsafe { api.GetProcAddress(c_name.as_ptr()).cast() }
        };
        let full = egl::Egl::load_with(get_proc);
        Ok(Self {
            _lib: lib,
            api: full,
        })
    }
}

pub struct LoadedGles {
    _lib: Library,
    pub api: gles::Gles2,
}

// SAFETY: `Library` and immutable GLES dispatch pointers are safe to share across threads.
unsafe impl Send for LoadedGles {}
// SAFETY: `Gles2` dispatch table is immutable after initialization.
unsafe impl Sync for LoadedGles {}

impl LoadedGles {
    pub fn load(egl: &LoadedEgl) -> Result<Self, String> {
        let lib = open_any(&["libGLESv2.so.2", "libGLESv2.so"])?;
        let api = gles::Gles2::load_with(|sym| resolve_symbol(&lib, Some(&egl.api), sym));
        if !api.Clear.is_loaded() || !api.ReadPixels.is_loaded() {
            return Err("libGLESv2 missing core GLES symbols".to_string());
        }
        Ok(Self { _lib: lib, api })
    }

    pub fn drain_errors(&self) -> u32 {
        let mut count = 0u32;
        for _ in 0..64 {
            // SAFETY: caller holds a current GLES context on this thread.
            let err = unsafe { self.api.GetError() };
            if err == gles::NO_ERROR {
                break;
            }
            count += 1;
        }
        count
    }
}

#[cfg(target_os = "linux")]
pub struct LoadedDesktopGl {
    _lib: Library,
    pub api: gl::Gl,
}

#[cfg(target_os = "linux")]
impl LoadedDesktopGl {
    pub fn load(egl: &LoadedEgl) -> Result<Self, String> {
        let lib = open_any(&["libGL.so.1", "libGL.so"])?;
        let api = gl::Gl::load_with(|sym| {
            if egl.api.GetProcAddress.is_loaded()
                && let Ok(c_name) = CString::new(sym)
            {
                // SAFETY: `eglGetProcAddress` resolves Desktop GL entry points after EGL_OPENGL_API activation.
                let p = unsafe { egl.api.GetProcAddress(c_name.as_ptr()) };
                if !p.is_null() {
                    return p.cast();
                }
            }
            resolve_symbol(&lib, None, sym)
        });
        if !api.DrawBuffers.is_loaded() || !api.DepthRange.is_loaded() {
            return Err("Desktop GL missing glDrawBuffers/glDepthRange".to_string());
        }
        Ok(Self { _lib: lib, api })
    }

    pub fn drain_errors(&self) -> u32 {
        let mut count = 0u32;
        for _ in 0..64 {
            // SAFETY: caller holds a current Desktop GL context on this thread.
            let err = unsafe { self.api.GetError() };
            if err == gl::NO_ERROR {
                break;
            }
            count += 1;
        }
        count
    }
}

fn open_any(candidates: &[&str]) -> Result<Library, String> {
    let mut last_err = String::new();
    for name in candidates {
        // SAFETY: loads a standard system graphics DSO by SONAME.
        match unsafe { Library::new(*name) } {
            Ok(lib) => return Ok(lib),
            Err(err) => last_err = err.to_string(),
        }
    }
    Err(format!("failed to load {candidates:?}: {last_err}"))
}

fn resolve_symbol(lib: &Library, egl: Option<&egl::Egl>, name: &str) -> *const c_void {
    let mut bytes = Vec::with_capacity(name.len() + 1);
    bytes.extend_from_slice(name.as_bytes());
    bytes.push(0);
    // SAFETY: `bytes` is NUL-terminated; raw pointer is consumed immediately by `gl_generator`.
    if let Ok(sym) = unsafe { lib.get::<*const c_void>(bytes.as_slice()) } {
        let ptr = *sym;
        if !ptr.is_null() {
            return ptr;
        }
    }
    if let Some(egl_api) = egl
        && egl_api.GetProcAddress.is_loaded()
        && let Ok(c_name) = CString::new(name)
    {
        // SAFETY: `eglGetProcAddress` returns either null or a valid proc address.
        return unsafe { egl_api.GetProcAddress(c_name.as_ptr()).cast() };
    }
    ptr::null()
}
