//! Shared scene composition types and headless `libgfxstream_backend.so` C ABI wrappers
//! (`bridge/android_window_bridge.h`).

#[cfg(all(target_os = "android", feature = "android-graphics"))]
use std::ffi::{CStr, CString, c_char, c_void};
#[cfg(unix)]
use std::os::fd::{BorrowedFd, OwnedFd};
#[cfg(all(target_os = "android", feature = "android-graphics"))]
use std::ptr::NonNull;

use crate::pixel::PixelRect;

pub const ASL_BLEND_NONE: i32 = 1;
pub const ASL_BLEND_PREMULTIPLIED: i32 = 2;

/// Android `ADATASPACE_SRGB` (`STANDARD_BT709 | TRANSFER_SRGB | RANGE_FULL`).
pub const ADATASPACE_SRGB: i32 = 142_671_872;

#[derive(Debug)]
pub struct AslComposeLayer {
    pub plane_id: u32,
    pub cb_handle: u32,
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
    pub drm_fourcc: u32,
    pub dataspace: i32,
    pub damage_rect: Option<PixelRect>,
    #[cfg(unix)]
    pub acquire_fence: Option<OwnedFd>,
}

impl AslComposeLayer {
    /// Restricts this layer's source rect to an external buffer's active crop rectangle.
    pub fn apply_crop(&mut self, crop: [i32; 4], buf_w: i32, buf_h: i32) {
        (self.src_left, self.src_top, self.src_right, self.src_bottom) =
            crate::viewport::apply_external_crop(
                (self.src_left, self.src_top, self.src_right, self.src_bottom),
                crop,
                buf_w,
                buf_h,
            );
    }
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
    },
    Discarded {
        seq: u64,
    },
}

/// Direct 2D dumb-FB file-descriptor upload source streamed straight into a locked
/// `AHardwareBuffer` via `pread` (preventing `SIGBUS`) without intermediate full-frame staging.
#[cfg(unix)]
#[derive(Clone, Copy)]
pub struct ShmFdSource<'a> {
    pub fd: BorrowedFd<'a>,
    pub base_offset: usize,
    pub src_stride: usize,
}

/// Distinguishes invalid guest buffer descriptors from host backend failures.
#[derive(Debug)]
pub enum ShmUploadError {
    InvalidSource(&'static str),
    Backend(String),
}

/// Metadata returned when exporting a 3D `ColorBuffer` over `AhbPoolSender`.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExportedColorBufferAhb {
    pub pool_id: u64,
    pub buf_id: u64,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
}

/// Host graphics backend abstraction consumed by `KmsServer`.
/// Implemented by native `AHardwareBuffer` 2D store + headless `libgfxstream_backend.so` +
/// `VsyncPresenter` on Android and by a mock in host tests.
#[cfg(unix)]
pub trait GraphicsBackend: Send + Sync + 'static {
    fn create_2d_buffer(&self, width: i32, height: i32, drm_fourcc: u32) -> Option<u32>;
    fn upload_2d_buffer(
        &self,
        cb_handle: u32,
        rect: PixelRect,
        source: ShmFdSource<'_>,
    ) -> Result<(), ShmUploadError>;
    fn open_color_buffer(&self, cb_handle: u32) -> bool;
    fn close_color_buffer(&self, cb_handle: u32);
    fn submit_scene(&self, seq: u64, kms_width: u32, kms_height: u32, layers: Vec<AslComposeLayer>);
    fn request_vblank(&self);

    fn attach_ahb_producer(&self, ctrl_fd: OwnedFd, side_fd: OwnedFd) -> Result<u64, i32> {
        let _ = (ctrl_fd, side_fd);
        Err(libc::ENOTSUP)
    }

    fn import_external_ahb(
        &self,
        req: asl_abi_kms::KmsImportExternalAhbReq,
        acquire_fence: Option<OwnedFd>,
    ) -> Result<u32, i32> {
        let _ = (req, acquire_fence);
        Err(libc::ENOTSUP)
    }

    fn release_external_ahb(&self, cb_handle: u32) -> Result<(), i32> {
        let _ = cb_handle;
        Err(libc::ENOTSUP)
    }

    fn attach_ahb_consumer(&self, ctrl_fd: OwnedFd, side_fd: OwnedFd) -> Result<u64, i32> {
        let _ = (ctrl_fd, side_fd);
        Err(libc::ENOTSUP)
    }

    fn export_color_buffer_ahb(
        &self,
        cb_handle: u32,
        peer_id: u64,
        acquire_fence: Option<OwnedFd>,
    ) -> Result<ExportedColorBufferAhb, i32> {
        let _ = (cb_handle, peer_id, acquire_fence);
        Err(libc::ENOTSUP)
    }
}

#[cfg(all(target_os = "android", feature = "android-graphics"))]
#[allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code
)]
mod sys {
    include!(concat!(env!("OUT_DIR"), "/android_window_bridge_sys.rs"));
}

#[cfg(all(target_os = "android", feature = "android-graphics"))]
pub fn open_color_buffer(cb_handle: u32) -> bool {
    // SAFETY: Pure value parameter forwarded to FrameBuffer::openColorBuffer.
    unsafe { sys::asl_gfxstream_open_color_buffer(cb_handle) == 0 }
}

#[cfg(all(target_os = "android", feature = "android-graphics"))]
pub fn close_color_buffer(cb_handle: u32) {
    // SAFETY: Safe for any valid handle (0 is ignored in C++).
    unsafe { sys::asl_gfxstream_close_color_buffer(cb_handle) };
}

/// Acquires one owned `AHardwareBuffer*` reference from gfxstream for `cb_handle`.
/// Caller is responsible for calling `AHardwareBuffer_release` on the returned pointer.
#[cfg(all(target_os = "android", feature = "android-graphics"))]
pub fn acquire_ahb(cb_handle: u32) -> Option<NonNull<c_void>> {
    // SAFETY: Pure value parameter; C++ returns an acquired AHardwareBuffer* or null.
    NonNull::new(unsafe { sys::asl_gfxstream_acquire_ahb(cb_handle) })
}

#[cfg(all(target_os = "android", feature = "android-graphics"))]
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

#[cfg(all(target_os = "android", feature = "android-graphics"))]
pub use sys::{AslExternalAhbInfo, AslExternalAhbReleaseFenceCallback, AslExternalAhbResolver};

/// Registers or clears the external `AHardwareBuffer` resolver callback invoked by gfxstream.
///
/// # Safety
/// `opaque` must remain valid for any concurrent `resolver` invocation until cleared via
/// `set_external_ahb_resolver(None, std::ptr::null_mut())`.
#[cfg(all(target_os = "android", feature = "android-graphics"))]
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
#[cfg(all(target_os = "android", feature = "android-graphics"))]
pub unsafe fn set_external_ahb_release_fence_callback(
    callback: AslExternalAhbReleaseFenceCallback,
    opaque: *mut c_void,
) {
    // SAFETY: Caller upholds the `# Safety` contract for `callback` and `opaque`.
    unsafe { sys::asl_gfxstream_set_external_ahb_release_fence_callback(callback, opaque) };
}

#[cfg(all(target_os = "android", feature = "android-graphics"))]
pub fn set_vulkan_loader(handle: Option<NonNull<c_void>>) {
    let raw = handle.map_or(std::ptr::null_mut(), NonNull::as_ptr);
    // SAFETY: Caller keeps `handle` alive for gfxstream's process lifetime (or passes null).
    unsafe { sys::asl_gfxstream_set_vulkan_loader(raw) };
}

#[cfg(all(target_os = "android", feature = "android-graphics"))]
pub fn set_gfxstream_env(key: &str, value: &str) {
    let (Ok(c_key), Ok(c_val)) = (CString::new(key), CString::new(value)) else {
        return;
    };
    // SAFETY: `c_key` and `c_val` are valid NUL-terminated C strings for the duration of the call.
    unsafe { sys::asl_gfxstream_set_env(c_key.as_ptr(), c_val.as_ptr()) };
}
