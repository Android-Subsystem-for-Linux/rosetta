//! Shared scene composition types and headless `libgfxstream_backend.so` C ABI wrappers
//! (`bridge/android_window_bridge.h`).

#[cfg(unix)]
use std::collections::HashMap;
#[cfg(all(target_os = "android", feature = "android-display"))]
use std::ffi::{CStr, c_char, c_void};
#[cfg(unix)]
use std::os::fd::{BorrowedFd, OwnedFd};
#[cfg(all(target_os = "android", feature = "android-display"))]
use std::ptr::NonNull;

use crate::pixel::PixelRect;

pub const ROSETTA_COMPOSE_DEVICE: u32 = 2;
pub const ROSETTA_COMPOSE_SOLID_COLOR: u32 = 3;

pub const ROSETTA_BLEND_NONE: i32 = 1;
pub const ROSETTA_BLEND_PREMULTIPLIED: i32 = 2;

pub const ROSETTA_TRANSFORM_NONE: u32 = 0;
pub const ROSETTA_TRANSFORM_FLIP_H: u32 = 1;
pub const ROSETTA_TRANSFORM_FLIP_V: u32 = 2;
pub const ROSETTA_TRANSFORM_ROT_180: u32 = 3;
pub const ROSETTA_TRANSFORM_ROT_90: u32 = 4;
pub const ROSETTA_TRANSFORM_FLIP_H_ROT_90: u32 = 5;
pub const ROSETTA_TRANSFORM_FLIP_V_ROT_90: u32 = 6;
pub const ROSETTA_TRANSFORM_ROT_270: u32 = 7;

pub const ROSETTA_LAYER_FLAG_DIRECT_SCANOUT: u32 = 1 << 0;
pub const ROSETTA_LAYER_FLAG_ALLOW_TEARING: u32 = 1 << 1;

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
pub struct RosettaComposeLayer {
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

/// Async presentation outcome returned by `VsyncPresenter` (or a host test backend) to `WaylandServer`.
#[derive(Debug)]
pub enum FrameResult {
    /// Transaction submitted to SurfaceFlinger at VSYNC; release frame callbacks so clients
    /// can begin rendering the next frame without missing a VSYNC while `OnComplete` is pending.
    Submitted {
        seq: u64,
    },
    Presented {
        seq: u64,
        vsync_time_ns: u64,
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

/// Host graphics backend abstraction consumed by `WaylandServer`.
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
    fn submit_scene(&self, seq: u64, layers: Vec<RosettaComposeLayer>);
}

#[cfg(all(target_os = "android", feature = "android-display"))]
unsafe extern "C" {
    fn rosetta_gfxstream_open_color_buffer(cb_handle: u32) -> i32;
    fn rosetta_gfxstream_close_color_buffer(cb_handle: u32);
    fn rosetta_gfxstream_acquire_ahb(cb_handle: u32) -> *mut c_void;
    fn rosetta_gfxstream_get_device_info(
        vendor: *mut *const c_char,
        renderer: *mut *const c_char,
        version: *mut *const c_char,
    ) -> i32;
}

#[cfg(all(target_os = "android", feature = "android-display"))]
pub fn open_color_buffer(cb_handle: u32) -> bool {
    // SAFETY: Pure value parameter forwarded to FrameBuffer::openColorBuffer.
    unsafe { rosetta_gfxstream_open_color_buffer(cb_handle) == 0 }
}

#[cfg(all(target_os = "android", feature = "android-display"))]
pub fn close_color_buffer(cb_handle: u32) {
    // SAFETY: Safe for any valid handle (0 is ignored in C++).
    unsafe { rosetta_gfxstream_close_color_buffer(cb_handle) };
}

/// Acquires one owned `AHardwareBuffer*` reference from gfxstream for `cb_handle`.
/// Caller is responsible for calling `AHardwareBuffer_release` on the returned pointer.
#[cfg(all(target_os = "android", feature = "android-display"))]
pub fn acquire_ahb(cb_handle: u32) -> Option<NonNull<c_void>> {
    // SAFETY: Pure value parameter; C++ returns an acquired AHardwareBuffer* or null.
    NonNull::new(unsafe { rosetta_gfxstream_acquire_ahb(cb_handle) })
}

#[cfg(all(target_os = "android", feature = "android-display"))]
pub fn device_info() -> Option<GpuDeviceInfo> {
    let mut vendor: *const c_char = std::ptr::null();
    let mut renderer: *const c_char = std::ptr::null();
    let mut version: *const c_char = std::ptr::null();
    // SAFETY: Output pointers are valid stack addresses; returned strings are owned by FrameBuffer.
    let rc = unsafe { rosetta_gfxstream_get_device_info(&mut vendor, &mut renderer, &mut version) };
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
