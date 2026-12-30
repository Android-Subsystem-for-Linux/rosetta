//! Lightweight Android/Bionic host system primitives: system properties, cached device API level,
//! Bionic allocator page purging (`mallopt`), and Linux kernel thread ID.

/// Bionic `mallopt` parameter to reclaim unused pages on Android 10–13 (API 29–33).
pub const ANDROID_M_PURGE: i32 = -101;
/// Bionic `mallopt` parameter to aggressively reclaim all unused pages on Android 14+ (API 34+).
pub const ANDROID_M_PURGE_ALL: i32 = -104;

/// Selects Bionic `mallopt` purge parameter: `M_PURGE_ALL` (-104) on Android 14+ (API 34+),
/// `M_PURGE` (-101) on Android 10–13 (API 29–33).
pub const fn preferred_mallopt_purge_param(api_level: i32) -> i32 {
    if api_level >= 34 {
        ANDROID_M_PURGE_ALL
    } else {
        ANDROID_M_PURGE
    }
}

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

    use super::{
        ANDROID_M_PURGE, ANDROID_M_PURGE_ALL, normalize_property_value,
        preferred_mallopt_purge_param,
    };

    const _: () = {
        assert!(ANDROID_M_PURGE == ndk_sys::M_PURGE);
        assert!(ANDROID_M_PURGE_ALL == ndk_sys::M_PURGE_ALL);
    };

    #[allow(
        non_camel_case_types,
        non_snake_case,
        non_upper_case_globals,
        dead_code,
        clippy::all,
        reason = "bindgen output from NDK <sys/system_properties.h>"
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
            unsafe { ndk_sys::android_get_device_api_level() }.max(0)
        })
    }

    /// Returns the calling thread's Linux kernel TID (`SYS_gettid`).
    pub fn current_thread_tid() -> i32 {
        rustix::thread::gettid().as_raw_nonzero().get()
    }

    /// Reclaims idle allocator pages via Bionic `mallopt` (`M_PURGE_ALL` on API 34+ with
    /// fallback to `M_PURGE`).
    pub fn purge_allocator_memory() {
        let preferred = preferred_mallopt_purge_param(device_api_level());
        // SAFETY: Bionic `mallopt` (public since API 26) with `M_PURGE_ALL`/`M_PURGE` is a
        // thread-safe advisory allocator page-reclaim hint.
        unsafe {
            if ndk_sys::mallopt(preferred, 0) == 0 && preferred != ANDROID_M_PURGE {
                let _ = ndk_sys::mallopt(ANDROID_M_PURGE, 0);
            }
        }
    }
}

#[cfg(target_os = "android")]
pub use android::{
    current_thread_tid, device_api_level, purge_allocator_memory, read_system_property,
};

#[cfg(not(target_os = "android"))]
/// No-op on non-Android hosts where Bionic `mallopt` purge parameters do not exist.
pub fn purge_allocator_memory() {}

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

    #[test]
    fn mallopt_purge_param_selects_m_purge_all_on_api_34_plus() {
        assert_eq!(preferred_mallopt_purge_param(29), ANDROID_M_PURGE);
        assert_eq!(preferred_mallopt_purge_param(33), ANDROID_M_PURGE);
        assert_eq!(preferred_mallopt_purge_param(34), ANDROID_M_PURGE_ALL);
        assert_eq!(preferred_mallopt_purge_param(36), ANDROID_M_PURGE_ALL);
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
