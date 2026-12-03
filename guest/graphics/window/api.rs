//! In-process C ABI shared by the Rust Wayland EGL platform and its lazily loaded window provider.
use std::ffi::c_void;

pub type Swap = unsafe extern "system" fn(*const c_void, *const c_void) -> u32;

#[repr(C)]
pub struct OpenWindow {
    pub state: *mut c_void,
    pub native: usize,
}

#[repr(C)]
pub struct WindowApi {
    pub create: unsafe extern "C" fn(*mut c_void, *mut c_void) -> OpenWindow,
    pub swap: unsafe extern "C" fn(*mut c_void, *const c_void, *const c_void, Swap) -> bool,
    pub interval: unsafe extern "C" fn(*mut c_void, i32),
    pub destroy: unsafe extern "C" fn(*mut c_void),
}
