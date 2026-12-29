//! Lazy `libadrenotools.so` custom Android Vulkan HAL driver loader, APK ZIP/ZIP64 entry range
//! locator, and `/proc/self/maps` mapping-identity verification.

use std::path::PathBuf;

mod zip_entry;

pub use zip_entry::{ZipEntryRange, locate_stored_zip_entry};

/// Resolved location of a custom Vulkan driver `.so` on disk or inside an APK ZIP archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CustomDriverLocation {
    /// Regular filesystem path to a `.so` file.
    RegularFile(PathBuf),
    /// Uncompressed (`STORED`) entry inside an APK/ZIP archive (`<apk_path>!/<entry_path>`).
    ApkEntry {
        apk_path: PathBuf,
        entry_path: String,
    },
}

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
    /// via `libadrenotools.so`.
    ///
    /// - For a regular filesystem driver, `custom_driver_dir` must end with `/`
    ///   (e.g. `"/data/user/0/.../turnip/"`).
    /// - For an uncompressed APK entry, `custom_driver_dir` must NOT end with `/`
    ///   (e.g. `"/data/app/.../split_graphics_turnip.apk!/lib/arm64-v8a"`), matching `hook_lib_dir`
    ///   so Bionic's ZIP linker lookup does not produce a double slash.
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

/// Validates an absolute custom Vulkan driver `.so` path — either a regular file path or an
/// uncompressed APK entry path (`<apkPath>!/<entryPath>`) — and splits it into
/// `(custom_driver_dir, custom_driver_name, location)` for `adrenotools_open_libvulkan` and
/// `/proc/self/maps` verification.
///
/// - Regular file paths return `custom_driver_dir` WITH a trailing `/`
///   (e.g. `"/data/user/0/app/files/turnip/"`).
/// - APK entry paths return `custom_driver_dir` WITHOUT a trailing `/`
///   (e.g. `"/data/app/.../split_graphics_turnip.apk!/lib/arm64-v8a"`), matching `hookLibDir` so
///   Bionic's ZIP linker lookup never constructs a double slash.
pub fn split_custom_vulkan_driver_path(
    driver_path: &str,
) -> Result<(String, String, CustomDriverLocation), String> {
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

    if let Some((apk_path, entry_path)) = driver_path.split_once("!/") {
        if entry_path.contains("!/") {
            return Err(format!(
                "custom Vulkan driver APK path must contain a single '!/': '{driver_path}'"
            ));
        }
        validate_absolute_file_path(apk_path, "custom Vulkan driver APK path")?;
        if entry_path.is_empty() || entry_path.starts_with('/') || entry_path.ends_with('/') {
            return Err(format!(
                "custom Vulkan driver APK entry path is invalid: '{driver_path}'"
            ));
        }
        for segment in entry_path.split('/') {
            if segment.is_empty() || segment == "." || segment == ".." {
                return Err(format!(
                    "custom Vulkan driver APK entry path has invalid segment: '{driver_path}'"
                ));
            }
        }
        let Some((entry_dir, file_name)) = entry_path.rsplit_once('/') else {
            return Err(format!(
                "custom Vulkan driver APK entry must reside in a directory (e.g. lib/arm64-v8a/...): '{driver_path}'"
            ));
        };
        let driver_dir = format!("{apk_path}!/{entry_dir}");
        return Ok((
            driver_dir,
            file_name.to_string(),
            CustomDriverLocation::ApkEntry {
                apk_path: PathBuf::from(apk_path),
                entry_path: entry_path.to_string(),
            },
        ));
    }

    let (dir_with_slash, file_name) =
        validate_absolute_file_path(driver_path, "custom Vulkan driver path")?;
    Ok((
        dir_with_slash.to_string(),
        file_name.to_string(),
        CustomDriverLocation::RegularFile(PathBuf::from(driver_path)),
    ))
}

fn validate_absolute_file_path<'a>(
    path: &'a str,
    label: &str,
) -> Result<(&'a str, &'a str), String> {
    if path.is_empty() || !path.starts_with('/') || path.ends_with('/') {
        return Err(format!("{label} must be an absolute file path: '{path}'"));
    }
    for segment in path.split('/') {
        if segment == ".." {
            return Err(format!("{label} must not contain '..': '{path}'"));
        }
    }
    let slash = path
        .rfind('/')
        .ok_or_else(|| format!("invalid {label}: '{path}'"))?;
    let file_name = &path[slash + 1..];
    if file_name.is_empty() || file_name == "." || file_name == ".." {
        return Err(format!("{label} has invalid filename: '{path}'"));
    }
    Ok((&path[..=slash], file_name))
}

/// Checks whether a `/proc/self/maps` snapshot contains a mapping matching the given Linux
/// `(dev_major, dev_minor, ino)` file identity and optional `[start, end)` file offset range.
/// Used to confirm `libadrenotools` actually mapped the requested custom driver (or exact ZIP
/// entry inside a Split APK) instead of silently falling back to the system vendor ICD.
pub fn proc_maps_contains_file(
    maps: &str,
    dev_major: u64,
    dev_minor: u64,
    ino: u64,
    offset_range: Option<(u64, u64)>,
) -> bool {
    if ino == 0 {
        return false;
    }
    if let Some((start, end)) = offset_range
        && start >= end
    {
        return false;
    }
    for line in maps.lines() {
        let mut fields = line.split_whitespace();
        let (_range, _perms, Some(offset_hex), Some(dev), Some(inode)) = (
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
        if let (Ok(map_offset), Ok(maj), Ok(min), Ok(parsed_ino)) = (
            u64::from_str_radix(offset_hex, 16),
            u64::from_str_radix(maj_hex, 16),
            u64::from_str_radix(min_hex, 16),
            inode.parse::<u64>(),
        ) && maj == dev_major
            && min == dev_minor
            && parsed_ino == ino
        {
            match offset_range {
                Some((start, end)) if !(start <= map_offset && map_offset < end) => continue,
                _ => return true,
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::{CustomDriverLocation, proc_maps_contains_file, split_custom_vulkan_driver_path};
    use std::path::PathBuf;

    #[test]
    fn splits_valid_custom_vulkan_driver_paths() {
        assert_eq!(
            split_custom_vulkan_driver_path("/data/user/0/app/files/turnip/libvulkan_freedreno.so"),
            Ok((
                "/data/user/0/app/files/turnip/".to_string(),
                "libvulkan_freedreno.so".to_string(),
                CustomDriverLocation::RegularFile(PathBuf::from(
                    "/data/user/0/app/files/turnip/libvulkan_freedreno.so"
                )),
            ))
        );
        assert_eq!(
            split_custom_vulkan_driver_path("/vulkan.so"),
            Ok((
                "/".to_string(),
                "vulkan.so".to_string(),
                CustomDriverLocation::RegularFile(PathBuf::from("/vulkan.so")),
            ))
        );
        assert_eq!(
            split_custom_vulkan_driver_path(
                "/data/app/~~abc/pkg/split_graphics_turnip.apk!/lib/arm64-v8a/libvulkan_freedreno.so"
            ),
            Ok((
                "/data/app/~~abc/pkg/split_graphics_turnip.apk!/lib/arm64-v8a".to_string(),
                "libvulkan_freedreno.so".to_string(),
                CustomDriverLocation::ApkEntry {
                    apk_path: PathBuf::from("/data/app/~~abc/pkg/split_graphics_turnip.apk"),
                    entry_path: "lib/arm64-v8a/libvulkan_freedreno.so".to_string(),
                },
            ))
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
            "!/lib/arm64-v8a/libvulkan_freedreno.so",
            "/data/app/split.apk!/",
            "/data/app/split.apk!//lib/arm64-v8a/libvulkan_freedreno.so",
            "/data/app/split.apk!/libvulkan_freedreno.so",
            "/data/app/split.apk!/lib/../libvulkan_freedreno.so",
            "/data/app/split.apk!/lib/./libvulkan_freedreno.so",
            "/data/app/split.apk!/lib/arm64-v8a/",
            "/data/app/split.apk!/a!/lib/arm64-v8a/libvulkan_freedreno.so",
            "/data/../split.apk!/lib/arm64-v8a/libvulkan_freedreno.so",
            "/data/app/!/lib/arm64-v8a/libvulkan_freedreno.so",
        ] {
            assert!(
                split_custom_vulkan_driver_path(bad).is_err(),
                "expected error for {bad:?}"
            );
        }
    }

    #[test]
    fn detects_mapped_driver_by_dev_inode_and_optional_offset_range() {
        let maps = "\
7b12000000-7b12010000 r--p 00000000 fe:28 987654   /data/user/0/app/files/turnip/libvulkan_freedreno.so
7b12100000-7b12120000 r--p 00004000 fe:28 555555   /data/app/pkg/split_graphics_turnip.apk
7b12200000-7b12300000 r-xp 00108000 fe:28 555555   /data/app/pkg/split_graphics_turnip.apk
7b13000000-7b13010000 r-xp 00000000 00:00 0        [anon:dalvik]
";
        assert!(proc_maps_contains_file(maps, 0xfe, 0x28, 987_654, None));
        assert!(!proc_maps_contains_file(maps, 0xfe, 0x28, 111_111, None));
        assert!(!proc_maps_contains_file(maps, 0xfe, 0x29, 987_654, None));
        assert!(!proc_maps_contains_file(maps, 0, 0, 0, None));

        // Exact ZIP entry offset range inside Split APK matches [0x104000, 0x200000).
        assert!(proc_maps_contains_file(
            maps,
            0xfe,
            0x28,
            555_555,
            Some((0x104000, 0x200000)),
        ));
        // DEX/manifest mapped at 0x4000 must not satisfy a driver range starting at 0x104000.
        assert!(!proc_maps_contains_file(
            maps,
            0xfe,
            0x28,
            555_555,
            Some((0x200000, 0x300000)),
        ));
        // Exclusive upper bound and empty/inverted range must not match.
        assert!(!proc_maps_contains_file(
            maps,
            0xfe,
            0x28,
            555_555,
            Some((0x0, 0x4000)),
        ));
        assert!(!proc_maps_contains_file(
            maps,
            0xfe,
            0x28,
            555_555,
            Some((0x4000, 0x4000)),
        ));
    }
}
