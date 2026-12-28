//! Lazy `libadrenotools.so` custom Android Vulkan HAL driver loader and `/proc/self/maps`
//! mapping-identity verification.

#[cfg(target_os = "android")]
mod android {
    use std::ffi::{CStr, c_int, c_void};
    use std::ptr::NonNull;
    use std::sync::OnceLock;

    use libloading::os::unix::Library;

    #[allow(
        non_camel_case_types,
        non_snake_case,
        non_upper_case_globals,
        dead_code,
        reason = "bindgen output from <adrenotools/driver.h>"
    )]
    mod sys {
        include!(concat!(env!("OUT_DIR"), "/adrenotools_sys.rs"));
    }

    type OpenLibvulkanFn = unsafe extern "C" fn(
        dlopen_flags: c_int,
        feature_flags: c_int,
        tmp_lib_dir: *const libc::c_char,
        hook_lib_dir: *const libc::c_char,
        custom_driver_dir: *const libc::c_char,
        custom_driver_name: *const libc::c_char,
        file_redirect_dir: *const libc::c_char,
        user_mapping_handle: *mut *mut c_void,
    ) -> *mut c_void;

    // Verify our non-null fn pointer matches bindgen's exact `<adrenotools/driver.h>` signature.
    const _: fn(OpenLibvulkanFn) -> sys::asl_adrenotools_open_libvulkan_fn = |f| Some(f);

    /// Loaded isolated `libvulkan.so` handle redirected to a custom Android Vulkan driver.
    /// Closes the handle on drop unless transferred for process lifetime via [`Self::into_raw`].
    pub struct AdrenotoolsVulkanLoader {
        library: Library,
        pub get_instance_proc_addr: NonNull<c_void>,
    }

    impl AdrenotoolsVulkanLoader {
        /// Transfers ownership of the underlying `dlopen` handle without closing it.
        pub fn into_raw(self) -> NonNull<c_void> {
            NonNull::new(self.library.into_raw())
                .expect("live adrenotools dlopen handle is non-null")
        }
    }

    fn resolve_open_libvulkan() -> Option<OpenLibvulkanFn> {
        static OPEN_FN: OnceLock<Option<OpenLibvulkanFn>> = OnceLock::new();
        *OPEN_FN.get_or_init(|| {
            // SAFETY: Lazily loads `libadrenotools.so` for process lifetime only when a custom
            // Vulkan driver is explicitly requested so `liblinkernsbypass`'s constructor never
            // runs during standard system-Vulkan sessions.
            let lib = unsafe {
                Library::open(Some("libadrenotools.so"), libc::RTLD_NOW | libc::RTLD_LOCAL)
            }
            .ok()?;
            // SAFETY: `OpenLibvulkanFn` is statically checked against `adrenotools_open_libvulkan`.
            let func = unsafe { lib.get::<OpenLibvulkanFn>(c"adrenotools_open_libvulkan") }
                .ok()
                .map(|sym| *sym);
            if func.is_some() {
                std::mem::forget(lib);
            }
            func
        })
    }

    /// Opens an isolated `libvulkan.so` instance redirected to a custom Android Vulkan HAL driver
    /// via `libadrenotools.so`. `custom_driver_dir` must end with `/`.
    pub fn open_libvulkan(
        hook_lib_dir: &CStr,
        custom_driver_dir: &CStr,
        custom_driver_name: &CStr,
    ) -> Option<AdrenotoolsVulkanLoader> {
        let open_fn = resolve_open_libvulkan()?;
        // SAFETY: All string arguments are NUL-terminated C strings; `open_fn` matches
        // `adrenotools_open_libvulkan` from `<adrenotools/driver.h>`.
        let raw_handle = unsafe {
            open_fn(
                libc::RTLD_NOW | libc::RTLD_LOCAL,
                sys::ADRENOTOOLS_DRIVER_CUSTOM as c_int,
                std::ptr::null(),
                hook_lib_dir.as_ptr(),
                custom_driver_dir.as_ptr(),
                custom_driver_name.as_ptr(),
                std::ptr::null(),
                std::ptr::null_mut(),
            )
        };
        if raw_handle.is_null() {
            return None;
        }
        // SAFETY: `raw_handle` is a newly opened `dlopen` handle owned by `library`; `Library::drop`
        // closes it automatically if `vkGetInstanceProcAddr` lookup fails.
        let library = unsafe { Library::from_raw(raw_handle) };
        // SAFETY: `vkGetInstanceProcAddr` is an exported function symbol on Android `libvulkan.so`.
        let gipa = unsafe { library.get::<*mut c_void>(c"vkGetInstanceProcAddr") }
            .ok()
            .and_then(|sym| NonNull::new(*sym))?;
        Some(AdrenotoolsVulkanLoader {
            library,
            get_instance_proc_addr: gipa,
        })
    }
}

#[cfg(target_os = "android")]
pub use android::{AdrenotoolsVulkanLoader, open_libvulkan};

/// Validates an absolute custom Vulkan driver `.so` path and splits it into
/// `(driver_dir_with_trailing_slash, driver_filename)` as required by `adrenotools_open_libvulkan`.
pub fn split_custom_vulkan_driver_path(driver_path: &str) -> Result<(String, String), String> {
    if driver_path.is_empty() {
        return Err("custom Vulkan driver path must not be empty".into());
    }
    if driver_path.as_bytes().contains(&0) {
        return Err("custom Vulkan driver path contains NUL byte".into());
    }
    if !driver_path.starts_with('/') {
        return Err(format!(
            "custom Vulkan driver path must be absolute: '{driver_path}'"
        ));
    }
    if driver_path.ends_with('/') {
        return Err(format!(
            "custom Vulkan driver path must point to a .so file, not a directory: '{driver_path}'"
        ));
    }
    for segment in driver_path.split('/') {
        if segment == ".." {
            return Err(format!(
                "custom Vulkan driver path must not contain '..': '{driver_path}'"
            ));
        }
    }
    let slash = driver_path
        .rfind('/')
        .ok_or_else(|| format!("invalid custom Vulkan driver path: '{driver_path}'"))?;
    let file_name = &driver_path[slash + 1..];
    if file_name.is_empty() || file_name == "." || file_name == ".." {
        return Err(format!(
            "custom Vulkan driver path has invalid filename: '{driver_path}'"
        ));
    }
    let dir_with_slash = &driver_path[..=slash];
    Ok((dir_with_slash.to_string(), file_name.to_string()))
}

/// Checks whether a `/proc/self/maps` snapshot contains a mapping matching the given Linux
/// `(dev_major, dev_minor, ino)` file identity. Used to confirm `libadrenotools` actually mapped
/// the requested custom driver instead of silently falling back to the system vendor ICD.
pub fn proc_maps_contains_file(maps: &str, dev_major: u64, dev_minor: u64, ino: u64) -> bool {
    if ino == 0 {
        return false;
    }
    for line in maps.lines() {
        let mut fields = line.split_whitespace();
        let (_range, _perms, _offset, Some(dev), Some(inode)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            continue;
        };
        let Some((maj_hex, min_hex)) = dev.split_once(':') else {
            continue;
        };
        if let (Ok(maj), Ok(min), Ok(parsed_ino)) = (
            u64::from_str_radix(maj_hex, 16),
            u64::from_str_radix(min_hex, 16),
            inode.parse::<u64>(),
        ) && maj == dev_major
            && min == dev_minor
            && parsed_ino == ino
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::{proc_maps_contains_file, split_custom_vulkan_driver_path};

    #[test]
    fn splits_valid_custom_vulkan_driver_paths() {
        assert_eq!(
            split_custom_vulkan_driver_path("/data/user/0/app/files/turnip/libvulkan_freedreno.so"),
            Ok((
                "/data/user/0/app/files/turnip/".to_string(),
                "libvulkan_freedreno.so".to_string(),
            ))
        );
        assert_eq!(
            split_custom_vulkan_driver_path("/vulkan.so"),
            Ok(("/".to_string(), "vulkan.so".to_string()))
        );
    }

    #[test]
    fn rejects_invalid_custom_vulkan_driver_paths() {
        for bad in [
            "",
            "relative/vulkan.so",
            "/data/drivers/",
            "/data/../vulkan.so",
            "/data/.",
            "/data/bad\0.so",
        ] {
            assert!(
                split_custom_vulkan_driver_path(bad).is_err(),
                "expected error for {bad:?}"
            );
        }
    }

    #[test]
    fn detects_mapped_driver_by_dev_and_inode() {
        let maps = "\
7b12000000-7b12010000 r--p 00000000 fe:28 987654   /data/user/0/app/files/turnip/libvulkan_freedreno.so
7b13000000-7b13010000 r-xp 00000000 00:00 0        [anon:dalvik]
";
        assert!(proc_maps_contains_file(maps, 0xfe, 0x28, 987_654));
        assert!(!proc_maps_contains_file(maps, 0xfe, 0x28, 111_111));
        assert!(!proc_maps_contains_file(maps, 0xfe, 0x29, 987_654));
        assert!(!proc_maps_contains_file(maps, 0, 0, 0));
    }
}
