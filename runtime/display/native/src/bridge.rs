//! Shared scene composition types and headless `libgfxstream_backend.so` C ABI wrappers
//! (`bridge/android_window_bridge.h`).

#[cfg(unix)]
use std::collections::HashMap;
#[cfg(all(target_os = "android", feature = "android-display"))]
use std::ffi::{CStr, CString, c_char, c_void};
#[cfg(unix)]
use std::os::fd::{BorrowedFd, OwnedFd};
#[cfg(all(target_os = "android", feature = "android-display"))]
use std::ptr::NonNull;

use crate::pixel::PixelRect;

pub const ASL_COMPOSE_DEVICE: u32 = 2;
pub const ASL_COMPOSE_SOLID_COLOR: u32 = 3;

pub const ASL_BLEND_NONE: i32 = 1;
pub const ASL_BLEND_PREMULTIPLIED: i32 = 2;

pub const ASL_TRANSFORM_NONE: u32 = 0;
pub const ASL_TRANSFORM_FLIP_H: u32 = 1;
pub const ASL_TRANSFORM_FLIP_V: u32 = 2;
pub const ASL_TRANSFORM_ROT_180: u32 = 3;
pub const ASL_TRANSFORM_ROT_90: u32 = 4;
pub const ASL_TRANSFORM_FLIP_H_ROT_90: u32 = 5;
pub const ASL_TRANSFORM_FLIP_V_ROT_90: u32 = 6;
pub const ASL_TRANSFORM_ROT_270: u32 = 7;

pub const ASL_LAYER_FLAG_DIRECT_SCANOUT: u32 = 1 << 0;
pub const ASL_LAYER_FLAG_ALLOW_TEARING: u32 = 1 << 1;

/// Android `ADATASPACE_SRGB` (`STANDARD_BT709 | TRANSFER_SRGB | RANGE_FULL`).
pub const ADATASPACE_SRGB: i32 = 142_671_872;
/// Android `ADATASPACE_DISPLAY_P3` (`STANDARD_DCI_P3 | TRANSFER_SRGB | RANGE_FULL`).
pub const ADATASPACE_DISPLAY_P3: i32 = 143_261_696;
/// Android `ADATASPACE_BT2020_PQ` (`STANDARD_BT2020 | TRANSFER_ST2084 | RANGE_FULL`).
pub const ADATASPACE_BT2020_PQ: i32 = 163_971_072;
/// Android `ADATASPACE_BT2020_HLG` (`STANDARD_BT2020 | TRANSFER_HLG | RANGE_FULL`).
pub const ADATASPACE_BT2020_HLG: i32 = 168_165_376;
/// Android `ADATASPACE_SCRGB_LINEAR` (`STANDARD_BT709 | TRANSFER_LINEAR | RANGE_EXTENDED`).
pub const ADATASPACE_SCRGB_LINEAR: i32 = 406_913_024;

/// CIE 1931 xy chromaticity coordinate matching Android NDK `AColor_xy`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HdrColorXy {
    pub x: f32,
    pub y: f32,
}

/// SMPTE ST 2086 mastering display color volume matching Android NDK `AHdrMetadata_smpte2086`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HdrMetadataSmpte2086 {
    pub display_primary_red: HdrColorXy,
    pub display_primary_green: HdrColorXy,
    pub display_primary_blue: HdrColorXy,
    pub white_point: HdrColorXy,
    pub max_luminance: f32,
    pub min_luminance: f32,
}

/// CTA-861.3 HDR static metadata matching Android NDK `AHdrMetadata_cta861_3`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HdrMetadataCta8613 {
    pub max_content_light_level: f32,
    pub max_frame_average_light_level: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HdrStaticMetadata {
    pub smpte2086: Option<HdrMetadataSmpte2086>,
    pub cta861_3: Option<HdrMetadataCta8613>,
}

#[derive(Debug)]
pub struct AslComposeLayer {
    pub plane_id: u32,
    pub cb_handle: u32,
    pub compose_mode: u32,
    pub dst_left: i32,
    pub dst_top: i32,
    pub dst_right: i32,
    pub dst_bottom: i32,
    pub src_left: f32,
    pub src_top: f32,
    pub src_right: f32,
    pub src_bottom: f32,
    pub blend_mode: i32,
    pub alpha: f32,
    pub color_r: u8,
    pub color_g: u8,
    pub color_b: u8,
    pub color_a: u8,
    pub transform: u32,
    pub drm_fourcc: u32,
    pub dataspace: i32,
    pub hdr_metadata: HdrStaticMetadata,
    pub damage_rect: Option<PixelRect>,
    pub flags: u32,
    #[cfg(unix)]
    pub acquire_fence: Option<OwnedFd>,
}

#[derive(Clone, Debug)]
pub struct GpuDeviceInfo {
    pub vendor: String,
    pub renderer: String,
    pub version: String,
}

/// Async presentation outcome returned by `VsyncPresenter` (or a host test backend) to `KmsServer`.
#[derive(Debug)]
pub enum FrameResult {
    /// Transaction dispatched to SurfaceFlinger; `OnCommit`/`OnComplete` still pending.
    Submitted {
        seq: u64,
    },
    /// SurfaceFlinger latched the transaction for the next hardware VSYNC (`ASurfaceTransaction_OnCommit`,
    /// API 31+). Safe to release the guest compositor's page-flip event so frame N+1 can begin rendering
    /// without overwriting frame N; previous buffer references remain pinned until `Presented`.
    Committed {
        seq: u64,
        vsync_time_ns: u64,
    },
    Presented {
        seq: u64,
        vsync_time_ns: u64,
        /// Hardware display present fence (`ASurfaceTransactionStats_getPresentFenceFd` or GLES draw fence).
        #[cfg(unix)]
        present_fence: Option<OwnedFd>,
        /// Per-`cb_handle` hardware `sync_file` release fences for buffers replaced in this frame.
        #[cfg(unix)]
        release_fences: HashMap<u32, OwnedFd>,
    },
    Discarded {
        seq: u64,
    },
}

/// Direct 2D `wl_shm` upload source streamed straight into a locked `AHardwareBuffer` without
/// intermediate full-frame staging buffers.
#[derive(Clone, Copy)]
pub enum ShmSource<'a> {
    /// Read-only slice starting at byte offset 0 of the logical buffer (`pool_offset` applied).
    Slice { data: &'a [u8], src_stride: usize },
    /// Unsealed `wl_shm` file descriptor read safely via `pread` to prevent `SIGBUS`.
    #[cfg(unix)]
    Fd {
        fd: BorrowedFd<'a>,
        base_offset: usize,
        src_stride: usize,
    },
}

/// Distinguishes client protocol violations (`wl_shm::Error::InvalidFd`) from host backend failures.
#[derive(Debug)]
pub enum ShmUploadError {
    InvalidSource(&'static str),
    Backend(String),
}

/// Host graphics backend abstraction consumed by `KmsServer`.
/// Implemented by native `AHardwareBuffer` 2D store + headless `libgfxstream_backend.so` +
/// `VsyncPresenter` on Android and by a mock in host tests.
pub trait DisplayBackend: Send + Sync + 'static {
    fn create_2d_buffer(&self, width: i32, height: i32, drm_fourcc: u32) -> Option<u32>;
    fn upload_2d_buffer(
        &self,
        cb_handle: u32,
        rect: PixelRect,
        source: ShmSource<'_>,
    ) -> Result<(), ShmUploadError>;
    fn open_color_buffer(&self, cb_handle: u32) -> bool;
    fn close_color_buffer(&self, cb_handle: u32);
    fn submit_scene(&self, seq: u64, layers: Vec<AslComposeLayer>);
    fn request_vblank(&self);
}

#[cfg(all(target_os = "android", feature = "android-display"))]
#[allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code
)]
mod sys {
    include!(concat!(env!("OUT_DIR"), "/android_window_bridge_sys.rs"));
}

#[cfg(all(target_os = "android", feature = "android-display"))]
pub fn open_color_buffer(cb_handle: u32) -> bool {
    // SAFETY: Pure value parameter forwarded to FrameBuffer::openColorBuffer.
    unsafe { sys::asl_gfxstream_open_color_buffer(cb_handle) == 0 }
}

#[cfg(all(target_os = "android", feature = "android-display"))]
pub fn close_color_buffer(cb_handle: u32) {
    // SAFETY: Safe for any valid handle (0 is ignored in C++).
    unsafe { sys::asl_gfxstream_close_color_buffer(cb_handle) };
}

/// Acquires one owned `AHardwareBuffer*` reference from gfxstream for `cb_handle`.
/// Caller is responsible for calling `AHardwareBuffer_release` on the returned pointer.
#[cfg(all(target_os = "android", feature = "android-display"))]
pub fn acquire_ahb(cb_handle: u32) -> Option<NonNull<c_void>> {
    // SAFETY: Pure value parameter; C++ returns an acquired AHardwareBuffer* or null.
    NonNull::new(unsafe { sys::asl_gfxstream_acquire_ahb(cb_handle) })
}

#[cfg(all(target_os = "android", feature = "android-display"))]
pub fn device_info() -> Option<GpuDeviceInfo> {
    let mut vendor: *const c_char = std::ptr::null();
    let mut renderer: *const c_char = std::ptr::null();
    let mut version: *const c_char = std::ptr::null();
    // SAFETY: Output pointers are valid stack addresses; returned strings are owned by FrameBuffer.
    let rc =
        unsafe { sys::asl_gfxstream_get_device_info(&mut vendor, &mut renderer, &mut version) };
    if rc != 0 {
        return None;
    }
    let read_str = |p: *const c_char| -> String {
        if p.is_null() {
            String::new()
        } else {
            // SAFETY: FrameBuffer owns null-terminated static/member C strings for its lifetime.
            unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
        }
    };
    Some(GpuDeviceInfo {
        vendor: read_str(vendor),
        renderer: read_str(renderer),
        version: read_str(version),
    })
}

#[cfg(all(target_os = "android", feature = "android-display"))]
pub use sys::{AslExternalAhbInfo, AslExternalAhbReleaseFenceCallback, AslExternalAhbResolver};

/// Registers or clears the external `AHardwareBuffer` resolver callback invoked by gfxstream.
///
/// # Safety
/// `opaque` must remain valid for any concurrent `resolver` invocation until cleared via
/// `set_external_ahb_resolver(None, std::ptr::null_mut())`.
#[cfg(all(target_os = "android", feature = "android-display"))]
pub unsafe fn set_external_ahb_resolver(resolver: AslExternalAhbResolver, opaque: *mut c_void) {
    // SAFETY: Caller upholds the `# Safety` contract for `resolver` and `opaque`.
    unsafe { sys::asl_gfxstream_set_external_ahb_resolver(resolver, opaque) };
}

/// Registers or clears the external `AHardwareBuffer` release-fence callback invoked by gfxstream
/// when an asynchronous GPU read emits a native `sync_file` release fence.
///
/// # Safety
/// `opaque` must remain valid for any concurrent `callback` invocation until cleared via
/// `set_external_ahb_release_fence_callback(None, std::ptr::null_mut())`.
#[cfg(all(target_os = "android", feature = "android-display"))]
pub unsafe fn set_external_ahb_release_fence_callback(
    callback: AslExternalAhbReleaseFenceCallback,
    opaque: *mut c_void,
) {
    // SAFETY: Caller upholds the `# Safety` contract for `callback` and `opaque`.
    unsafe { sys::asl_gfxstream_set_external_ahb_release_fence_callback(callback, opaque) };
}

#[cfg(all(target_os = "android", feature = "android-display"))]
pub fn set_vulkan_loader(handle: Option<NonNull<c_void>>) {
    let raw = handle.map_or(std::ptr::null_mut(), NonNull::as_ptr);
    // SAFETY: Caller keeps `handle` alive for gfxstream's process lifetime (or passes null).
    unsafe { sys::asl_gfxstream_set_vulkan_loader(raw) };
}

#[cfg(all(target_os = "android", feature = "android-display"))]
pub fn set_gfxstream_env(key: &str, value: &str) {
    let (Ok(c_key), Ok(c_val)) = (CString::new(key), CString::new(value)) else {
        return;
    };
    // SAFETY: `c_key` and `c_val` are valid NUL-terminated C strings for the duration of the call.
    unsafe { sys::asl_gfxstream_set_env(c_key.as_ptr(), c_val.as_ptr()) };
}

#[cfg(all(target_os = "android", feature = "android-display"))]
pub struct AdrenotoolsVulkanLoader {
    pub handle: NonNull<c_void>,
    pub get_instance_proc_addr: NonNull<c_void>,
}

#[cfg(all(target_os = "android", feature = "android-display"))]
pub fn open_adrenotools_vulkan(
    hook_lib_dir: &CStr,
    custom_driver_dir: &CStr,
    custom_driver_name: &CStr,
) -> Option<AdrenotoolsVulkanLoader> {
    let mut gipa: *mut c_void = std::ptr::null_mut();
    // SAFETY: All three string arguments are valid NUL-terminated C strings and `gipa` is a valid stack slot.
    let ptr = unsafe {
        sys::asl_adrenotools_open_libvulkan(
            hook_lib_dir.as_ptr(),
            custom_driver_dir.as_ptr(),
            custom_driver_name.as_ptr(),
            &mut gipa,
        )
    };
    Some(AdrenotoolsVulkanLoader {
        handle: NonNull::new(ptr)?,
        get_instance_proc_addr: NonNull::new(gipa)?,
    })
}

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
