//! Android system properties, device API level, and kernel thread ID utilities.

use std::ffi::CStr;
use std::sync::OnceLock;

use crate::dl::load_sym;

/// Reads an Android system property via Bionic `libc::__system_property_get`.
pub fn read_system_property(name: &CStr) -> Option<String> {
    let mut buf = [0u8; 92];
    // SAFETY: `name` is NUL-terminated and `buf` provides `PROP_VALUE_MAX` (92) writable bytes.
    let len = unsafe { libc::__system_property_get(name.as_ptr(), buf.as_mut_ptr().cast()) };
    if len <= 0 {
        return None;
    }
    let slice = &buf[..(len as usize).min(buf.len() - 1)];
    let s = std::str::from_utf8(slice).ok()?.trim();
    if s.is_empty() {
        None
    } else {
        Some(s.to_owned())
    }
}

/// Returns the running Android device's SDK API level via Bionic `android_get_device_api_level`.
pub fn device_api_level() -> i32 {
    static API_LEVEL: OnceLock<i32> = OnceLock::new();
    *API_LEVEL.get_or_init(|| {
        type GetApiLevelFn = unsafe extern "C" fn() -> libc::c_int;
        // SAFETY: `android_get_device_api_level` is a Bionic API 29+ `int(void)` libc function.
        if let Some(f) = unsafe {
            load_sym::<GetApiLevelFn>(libc::RTLD_DEFAULT, c"android_get_device_api_level")
        } {
            // SAFETY: Thread-safe Bionic function taking no arguments.
            let level = unsafe { f() };
            if level > 0 {
                return level;
            }
        }
        read_system_property(c"ro.build.version.sdk")
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(0)
    })
}

/// Returns the calling thread's Linux kernel TID (`SYS_gettid`).
pub fn current_thread_tid() -> i32 {
    // SAFETY: `SYS_gettid` takes no arguments and always returns the calling thread's kernel TID.
    unsafe { libc::syscall(libc::SYS_gettid) as i32 }
}
