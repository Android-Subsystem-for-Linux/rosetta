//! Process-lifetime dynamic symbol resolution helpers for Android system libraries.

use std::ffi::{CStr, c_void};
use std::sync::OnceLock;

/// Returns a process-lifetime `dlopen` handle for `libandroid.so`, falling back to `RTLD_DEFAULT`.
pub(crate) fn libandroid_handle() -> *mut c_void {
    static HANDLE: OnceLock<usize> = OnceLock::new();
    *HANDLE.get_or_init(|| {
        // SAFETY: Opening system `libandroid.so` for process lifetime if not globally visible.
        let lib =
            unsafe { libc::dlopen(c"libandroid.so".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if lib.is_null() {
            libc::RTLD_DEFAULT as usize
        } else {
            lib as usize
        }
    }) as *mut c_void
}

/// Resolves a function pointer of exact ABI type `T` from an open `dlopen` handle.
///
/// # Safety
/// `handle` must be `RTLD_DEFAULT` or a valid process-lifetime `dlopen` handle, and `T` must
/// match the exact C ABI function pointer signature of `name`.
pub(crate) unsafe fn load_sym<T: Copy>(handle: *mut c_void, name: &CStr) -> Option<T> {
    const {
        assert!(std::mem::size_of::<T>() == std::mem::size_of::<*mut c_void>());
    }
    // SAFETY: Caller guarantees `handle` is valid and `name` is NUL-terminated.
    let ptr = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if ptr.is_null() {
        None
    } else {
        // SAFETY: Caller guarantees `T` matches the resolved C ABI function pointer signature.
        Some(unsafe { std::mem::transmute_copy(&ptr) })
    }
}

/// Resolves a function pointer from `lib_name`, keeping the handle open for process lifetime if
/// found, or closing it immediately and falling back to `RTLD_DEFAULT`.
///
/// # Safety
/// `T` must match the exact C ABI function pointer signature of `sym_name`.
pub(crate) unsafe fn load_sym_from<T: Copy>(lib_name: &CStr, sym_name: &CStr) -> Option<T> {
    const {
        assert!(std::mem::size_of::<T>() == std::mem::size_of::<*mut c_void>());
    }
    // SAFETY: `lib_name` is NUL-terminated; kept loaded if it provides `sym_name` and closed otherwise.
    let lib = unsafe { libc::dlopen(lib_name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    let mut sym = if !lib.is_null() {
        // SAFETY: `lib` is a valid `dlopen` handle and `sym_name` is NUL-terminated.
        unsafe { libc::dlsym(lib, sym_name.as_ptr()) }
    } else {
        std::ptr::null_mut()
    };
    if sym.is_null() {
        if !lib.is_null() {
            // SAFETY: `lib` did not provide `sym_name`; release the unused handle.
            unsafe { libc::dlclose(lib) };
        }
        // SAFETY: Fallback lookup in global symbol scope with NUL-terminated `sym_name`.
        sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, sym_name.as_ptr()) };
    }
    if sym.is_null() {
        None
    } else {
        // SAFETY: Caller guarantees `T` matches the exact C ABI function pointer signature.
        Some(unsafe { std::mem::transmute_copy(&sym) })
    }
}
