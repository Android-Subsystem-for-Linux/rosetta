//! Lazy `libadrenotools.so` custom Android Vulkan HAL driver loader and `/proc/self/maps`
//! mapping-identity verification.

#[cfg(target_os = "android")]
mod android {
    use std::ffi::{CStr, c_int, c_void};
    use std::ptr::NonNull;
    use std::sync::OnceLock;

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

    /// Loaded isolated `libvulkan.so` handle redirected to a custom Android Vulkan driver.
    pub struct AdrenotoolsVulkanLoader {
        pub handle: NonNull<c_void>,
        pub get_instance_proc_addr: NonNull<c_void>,
    }

    fn resolve_open_libvulkan() -> sys::asl_adrenotools_open_libvulkan_fn {
        static OPEN_FN: OnceLock<sys::asl_adrenotools_open_libvulkan_fn> = OnceLock::new();
        *OPEN_FN.get_or_init(|| {
            const {
                assert!(
                    std::mem::size_of::<sys::asl_adrenotools_open_libvulkan_fn>()
                        == std::mem::size_of::<*mut c_void>()
                );
            }
            // SAFETY: Lazily loads `libadrenotools.so` for process lifetime only when a custom
            // Vulkan driver is explicitly requested so `liblinkernsbypass`'s constructor never
            // runs during standard system-Vulkan sessions.
            let lib = unsafe {
                libc::dlopen(
                    c"libadrenotools.so".as_ptr(),
                    libc::RTLD_NOW | libc::RTLD_LOCAL,
                )
            };
            if lib.is_null() {
                return None;
            }
            // SAFETY: `lib` is a valid `dlopen` handle for `libadrenotools.so`.
            let sym = unsafe { libc::dlsym(lib, c"adrenotools_open_libvulkan".as_ptr()) };
            if sym.is_null() {
                return None;
            }
            // SAFETY: `sys::asl_adrenotools_open_libvulkan_fn` is generated directly from
            // `adrenotools_open_libvulkan` in `<adrenotools/driver.h>`, and `sym` is non-null.
            unsafe {
                std::mem::transmute_copy::<*mut c_void, sys::asl_adrenotools_open_libvulkan_fn>(
                    &sym,
                )
            }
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
        let handle = NonNull::new(raw_handle)?;
        // SAFETY: `handle` is a valid `dlopen` handle returned by `adrenotools_open_libvulkan`.
        let gipa = unsafe { libc::dlsym(handle.as_ptr(), c"vkGetInstanceProcAddr".as_ptr()) };
        let Some(get_instance_proc_addr) = NonNull::new(gipa) else {
            // SAFETY: `handle` was opened above and is not returned to the caller.
            unsafe { libc::dlclose(handle.as_ptr()) };
            return None;
        };
        Some(AdrenotoolsVulkanLoader {
            handle,
            get_instance_proc_addr,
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
            split_custom_vulkan_driver_path("/data/user/0/app/files/turnip/vulkan.ad07xx.so"),
            Ok((
                "/data/user/0/app/files/turnip/".to_string(),
                "vulkan.ad07xx.so".to_string(),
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
7b12000000-7b12010000 r--p 00000000 fe:28 987654   /data/user/0/app/files/turnip/vulkan.ad07xx.so
7b13000000-7b13010000 r-xp 00000000 00:00 0        [anon:dalvik]
";
        assert!(proc_maps_contains_file(maps, 0xfe, 0x28, 987_654));
        assert!(!proc_maps_contains_file(maps, 0xfe, 0x28, 111_111));
        assert!(!proc_maps_contains_file(maps, 0xfe, 0x29, 987_654));
        assert!(!proc_maps_contains_file(maps, 0, 0, 0));
    }
}
