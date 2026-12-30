//! Process-lifetime dynamic symbol resolution helpers for Android system libraries via
//! `libloading`.

use std::ffi::CStr;
use std::mem::ManuallyDrop;
use std::sync::OnceLock;

use libloading::os::unix::Library;

/// Returns a process-lifetime `Library` for `libandroid.so`, falling back to `RTLD_DEFAULT`.
pub(crate) fn libandroid() -> &'static Library {
    static LIB: OnceLock<ManuallyDrop<Library>> = OnceLock::new();
    LIB.get_or_init(|| {
        // SAFETY: Opening Android system `libandroid.so` for process lifetime.
        let lib =
            unsafe { Library::open(Some("libandroid.so"), libc::RTLD_NOW | libc::RTLD_LOCAL) }
                .unwrap_or_else(|_| {
                    // SAFETY: Non-closing `RTLD_DEFAULT` fallback held in `ManuallyDrop`.
                    unsafe { Library::from_raw(libc::RTLD_DEFAULT) }
                });
        ManuallyDrop::new(lib)
    })
}

/// Returns a process-lifetime `Library` for `libnativewindow.so`, falling back to `RTLD_DEFAULT`.
pub(crate) fn libnativewindow() -> &'static Library {
    static LIB: OnceLock<ManuallyDrop<Library>> = OnceLock::new();
    LIB.get_or_init(|| {
        // SAFETY: Opening Android system `libnativewindow.so` for process lifetime.
        let lib = unsafe {
            Library::open(
                Some("libnativewindow.so"),
                libc::RTLD_NOW | libc::RTLD_LOCAL,
            )
        }
        .unwrap_or_else(|_| {
            // SAFETY: Non-closing `RTLD_DEFAULT` fallback held in `ManuallyDrop`.
            unsafe { Library::from_raw(libc::RTLD_DEFAULT) }
        });
        ManuallyDrop::new(lib)
    })
}

/// Resolves a non-null symbol of exact ABI type `T` from a process-lifetime `Library`.
///
/// # Safety
/// `lib` must remain loaded for process lifetime and `T` must match the exact C ABI type of `name`.
pub(crate) unsafe fn load_sym<T: Copy>(lib: &Library, name: &CStr) -> Option<T> {
    // SAFETY: Caller guarantees `lib` is process-lifetime and `T` matches `name`'s ABI.
    unsafe { lib.get::<T>(name) }.ok().map(|sym| *sym)
}

/// Resolves an optional bindgen function-pointer typedef (`Option<unsafe extern "C" fn(...)>`)
/// from a process-lifetime `Library`.
///
/// # Safety
/// `lib` must remain loaded for process lifetime and `OptFn` must be an `Option<fn>` matching
/// `name`'s exact C ABI signature.
pub(crate) unsafe fn load_bindgen_fn<OptFn: Copy + Default>(lib: &Library, name: &CStr) -> OptFn {
    const {
        assert!(std::mem::size_of::<OptFn>() == std::mem::size_of::<*mut std::ffi::c_void>());
    }
    // SAFETY: `lib.get` fails if `dlsym` returns null; non-null pointers have valid `Some(fn)`
    // niche representation for `Option<unsafe extern "C" fn(...)>`.
    unsafe { lib.get::<OptFn>(name) }
        .ok()
        .map_or_default(|sym| *sym)
}
