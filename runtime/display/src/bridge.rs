//! Safe wrappers and shared data types around the Android window & composition C ABI
//! linked into `libgfxstream_backend.so` (`bridge/android_window_bridge.h`).

#[cfg(all(target_os = "android", feature = "android-display"))]
use std::ffi::{CStr, c_char, c_void};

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

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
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
    pub flags: u32,
}

#[derive(Clone, Debug)]
pub struct GpuDeviceInfo {
    pub vendor: String,
    pub renderer: String,
    pub version: String,
}

/// Async presentation outcome returned by `VsyncPresenter` (or a host test backend) to `WaylandServer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameResult {
    Presented { seq: u64, vsync_time_ns: u64 },
    Discarded { seq: u64 },
}

/// Host graphics backend abstraction consumed by `WaylandServer`.
/// Implemented by `libgfxstream_backend.so` + `VsyncPresenter` on Android and by a mock in host tests.
pub trait DisplayBackend: Send + Sync + 'static {
    fn create_2d_buffer(&self, width: i32, height: i32, drm_fourcc: u32) -> Option<u32>;
    #[allow(clippy::too_many_arguments)]
    fn update_2d_buffer(
        &self,
        cb_handle: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        drm_fourcc: u32,
        pixels: &[u8],
    ) -> Result<(), String>;
    fn open_color_buffer(&self, cb_handle: u32) -> bool;
    fn close_color_buffer(&self, cb_handle: u32);
    fn submit_scene(&self, seq: u64, layers: Vec<RosettaComposeLayer>);
}

#[cfg(all(target_os = "android", feature = "android-display"))]
unsafe extern "C" {
    fn rosetta_gfxstream_attach_window(native_window: *mut c_void, width: i32, height: i32) -> i32;
    fn rosetta_gfxstream_detach_window() -> i32;
    fn rosetta_gfxstream_open_color_buffer(cb_handle: u32) -> i32;
    fn rosetta_gfxstream_create_2d_buffer(width: i32, height: i32, drm_fourcc: u32) -> u32;
    fn rosetta_gfxstream_update_2d_buffer(
        cb_handle: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        drm_fourcc: u32,
        pixels: *const c_void,
    ) -> i32;
    fn rosetta_gfxstream_destroy_2d_buffer(cb_handle: u32);
    fn rosetta_gfxstream_present_scene(
        target_cb: u32,
        layers: *const RosettaComposeLayer,
        layer_count: u32,
        fb_width: i32,
        fb_height: i32,
    ) -> i32;
    fn rosetta_gfxstream_get_device_info(
        vendor: *mut *const c_char,
        renderer: *mut *const c_char,
        version: *mut *const c_char,
    ) -> i32;
}

/// Attaches a live `ANativeWindow*` to gfxstream's `FrameBuffer`.
///
/// # Safety
/// `native_window` must be a valid non-null `ANativeWindow*` whose reference count stays > 0
/// across the call.
#[cfg(all(target_os = "android", feature = "android-display"))]
pub unsafe fn attach_window(
    native_window: *mut c_void,
    width: i32,
    height: i32,
) -> Result<(), String> {
    // SAFETY: Caller guarantees `native_window` is a live `ANativeWindow*`.
    let rc = unsafe { rosetta_gfxstream_attach_window(native_window, width, height) };
    if rc == 0 {
        Ok(())
    } else {
        Err(format!(
            "rosetta_gfxstream_attach_window({width}x{height}) failed (rc={rc})"
        ))
    }
}

#[cfg(all(target_os = "android", feature = "android-display"))]
pub fn detach_window() -> Result<(), String> {
    // SAFETY: `rosetta_gfxstream_detach_window` takes no pointers and synchronizes with FrameBuffer.
    let rc = unsafe { rosetta_gfxstream_detach_window() };
    if rc == 0 {
        Ok(())
    } else {
        Err(format!("rosetta_gfxstream_detach_window failed (rc={rc})"))
    }
}

#[cfg(all(target_os = "android", feature = "android-display"))]
pub fn open_color_buffer(cb_handle: u32) -> bool {
    // SAFETY: Pure value parameter forwarded to FrameBuffer::openColorBuffer.
    unsafe { rosetta_gfxstream_open_color_buffer(cb_handle) == 0 }
}

#[cfg(all(target_os = "android", feature = "android-display"))]
pub fn create_2d_buffer(width: i32, height: i32, drm_fourcc: u32) -> Option<u32> {
    // SAFETY: Pure value parameters forwarded to FrameBuffer::createColorBuffer.
    let handle = unsafe { rosetta_gfxstream_create_2d_buffer(width, height, drm_fourcc) };
    if handle == 0 { None } else { Some(handle) }
}

#[cfg(all(target_os = "android", feature = "android-display"))]
pub fn update_2d_buffer(
    cb_handle: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    drm_fourcc: u32,
    pixels: &[u8],
) -> Result<(), String> {
    let needed = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| format!("2D update size overflow ({width}x{height})"))?;
    if pixels.len() < needed {
        return Err(format!(
            "2D update buffer too small for cb={cb_handle} ({width}x{height}): got {} < {needed}",
            pixels.len()
        ));
    }
    // SAFETY: `pixels` holds at least `width * height * 4` readable bytes for the duration of the call.
    let rc = unsafe {
        rosetta_gfxstream_update_2d_buffer(
            cb_handle,
            x,
            y,
            width,
            height,
            drm_fourcc,
            pixels.as_ptr().cast(),
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(format!(
            "rosetta_gfxstream_update_2d_buffer(cb={cb_handle}, {x},{y} {width}x{height}) failed (rc={rc})"
        ))
    }
}

#[cfg(all(target_os = "android", feature = "android-display"))]
pub fn destroy_2d_buffer(cb_handle: u32) {
    // SAFETY: Safe for any valid handle (0 is ignored in C++).
    unsafe { rosetta_gfxstream_destroy_2d_buffer(cb_handle) };
}

#[cfg(all(target_os = "android", feature = "android-display"))]
pub fn present_scene(
    target_cb: u32,
    layers: &[RosettaComposeLayer],
    fb_width: i32,
    fb_height: i32,
) -> Result<(), String> {
    let ptr = if layers.is_empty() {
        std::ptr::null()
    } else {
        layers.as_ptr()
    };
    // SAFETY: `ptr` points to `layers.len()` initialized `RosettaComposeLayer` structs.
    let rc = unsafe {
        rosetta_gfxstream_present_scene(target_cb, ptr, layers.len() as u32, fb_width, fb_height)
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(format!(
            "rosetta_gfxstream_present_scene(target={target_cb}, layers={}, {fb_width}x{fb_height}) failed (rc={rc})",
            layers.len()
        ))
    }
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
