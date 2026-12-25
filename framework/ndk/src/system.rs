//! Android system properties, device API level, and kernel thread ID utilities.

/// Trims an Android system property value, returning `None` when empty or whitespace-only.
pub fn normalize_property_value(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

#[cfg(target_os = "android")]
mod android {
    use std::ffi::{CStr, c_char, c_void};
    use std::sync::OnceLock;

    use super::normalize_property_value;

    #[allow(
        non_camel_case_types,
        non_snake_case,
        non_upper_case_globals,
        dead_code,
        clippy::all,
        reason = "bindgen output from NDK <sys/system_properties.h> and <android/api-level.h>"
    )]
    mod sys {
        include!(concat!(env!("OUT_DIR"), "/system_sys.rs"));
    }

    unsafe extern "C" fn copy_prop_value_cb(
        cookie: *mut c_void,
        _name: *const c_char,
        value: *const c_char,
        _serial: u32,
    ) {
        if cookie.is_null() || value.is_null() {
            return;
        }
        // SAFETY: Bionic invokes this callback synchronously inside
        // `__system_property_read_callback` with our exclusive `&mut Option<String>` cookie.
        let slot = unsafe { &mut *cookie.cast::<Option<String>>() };
        // SAFETY: `value` is a NUL-terminated C string valid for the duration of this callback.
        *slot = unsafe { CStr::from_ptr(value) }
            .to_str()
            .ok()
            .and_then(normalize_property_value);
    }

    /// Reads an Android system property via Bionic `__system_property_find` +
    /// `__system_property_read_callback` (API 26+), supporting arbitrarily long read-only
    /// properties without the 92-byte `__system_property_get` truncation limit.
    pub fn read_system_property(name: &CStr) -> Option<String> {
        // SAFETY: `name` is a valid NUL-terminated C string.
        let pi = unsafe { sys::__system_property_find(name.as_ptr()) };
        if pi.is_null() {
            return None;
        }
        let mut out: Option<String> = None;
        // SAFETY: `pi` is a non-null `prop_info*` returned by `__system_property_find` and
        // `out` lives across the synchronous callback invocation.
        unsafe {
            sys::__system_property_read_callback(
                pi,
                Some(copy_prop_value_cb),
                (&raw mut out).cast::<c_void>(),
            );
        }
        out
    }

    /// Returns the running Android device's SDK API level via Bionic
    /// `android_get_device_api_level` (API 29+).
    pub fn device_api_level() -> i32 {
        static API_LEVEL: OnceLock<i32> = OnceLock::new();
        *API_LEVEL.get_or_init(|| {
            // SAFETY: Thread-safe Bionic API 29+ function taking no arguments.
            unsafe { sys::android_get_device_api_level() }.max(0)
        })
    }

    /// Returns the calling thread's Linux kernel TID (`SYS_gettid`).
    pub fn current_thread_tid() -> i32 {
        rustix::thread::gettid().as_raw_nonzero().get()
    }
}

#[cfg(target_os = "android")]
pub use android::{current_thread_tid, device_api_level, read_system_property};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_property_value_trims_and_rejects_empty() {
        assert_eq!(normalize_property_value(""), None);
        assert_eq!(normalize_property_value("   \t\n "), None);
        assert_eq!(
            normalize_property_value("  Asia/Shanghai \n"),
            Some("Asia/Shanghai".to_owned())
        );
        let long = "a".repeat(200);
        assert_eq!(normalize_property_value(&long), Some(long));
    }

    #[cfg(target_os = "android")]
    #[test]
    fn android_system_properties_read_api_level_and_long_fingerprint() {
        let api = device_api_level();
        assert!(api >= 29, "expected Android API >= 29, got {api}");
        let sdk = read_system_property(c"ro.build.version.sdk")
            .and_then(|v| v.parse::<i32>().ok())
            .unwrap_or(0);
        assert_eq!(api, sdk);
        assert!(read_system_property(c"ro.asl.nonexistent.property.test").is_none());
        let fp = read_system_property(c"ro.build.fingerprint")
            .expect("ro.build.fingerprint should be readable");
        assert!(!fp.is_empty());
    }
}
