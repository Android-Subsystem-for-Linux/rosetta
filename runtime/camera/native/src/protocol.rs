//! Shared camera domain descriptors, UniFFI async host callback trait, and `libyuv` helpers.

use asl_dbus::{Errno, ErrnoError, errno_to_dbus, errno_with_msg};
use asl_dbus_contracts::camera::{
    CAM_CAP_FLAG_HW_ZERO_COPY, CAM_PIXFMT_NV12, CAM_PIXFMT_YU12, CAM_PIXFMT_YUYV, CameraDeviceWire,
    CameraSizeWire,
};
use asl_libyuv::OutputPixelFormat;

/// Maximum per-client capture buffer slots matching V4L2 `maxQueueSlots`.
pub const MAX_CLIENT_SLOTS: u32 = 32;

/// Key uniquely identifying one active host camera capture pipeline `(camera_index, mode)`.
pub type StreamKey = (u32, u32);

/// Typed host camera errors mapped cleanly to `dev.asl.Error.<ERRNO>` over D-Bus.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(target_os = "android", derive(uniffi::Error))]
pub enum CameraError {
    #[error("camera device not found: {reason}")]
    NoDevice { reason: String },
    #[error("camera permission denied: {reason}")]
    PermissionDenied { reason: String },
    #[error("camera busy: {reason}")]
    Busy { reason: String },
    #[error("camera I/O error: {reason}")]
    Io { reason: String },
}

impl CameraError {
    pub fn into_dbus_error(self) -> ErrnoError {
        match self {
            Self::NoDevice { reason } => errno_with_msg(Errno::ENODEV, reason),
            Self::PermissionDenied { reason } => errno_with_msg(Errno::EACCES, reason),
            Self::Busy { reason } => errno_with_msg(Errno::EBUSY, reason),
            Self::Io { reason } => errno_with_msg(Errno::EIO, reason),
        }
    }
}

/// Async foreign callback trait implemented directly by Kotlin `CameraSessionHost`.
#[cfg_attr(target_os = "android", uniffi::export(with_foreign))]
#[async_trait::async_trait]
pub trait CameraHost: Send + Sync {
    /// Fired on `0 <-> >0` active camera stream transitions so `CameraTrade` updates `isIdle`.
    fn on_active_streams_changed(&self, active_count: u32);

    /// Starts CameraX capture for `(camera_index, mode)` at `(width, height, fps)`.
    /// For `CAM_STREAM_MODE_HW_AHB`, `surface_window` is the non-zero `ANativeWindow*` pointer
    /// borrowed from Rust's `MediaImageReader`; for `CAM_STREAM_MODE_CPU_MEMFD` it is `0`.
    async fn start_stream(
        &self,
        camera_index: u32,
        mode: u32,
        width: u32,
        height: u32,
        fps: u32,
        surface_window: u64,
    ) -> Result<(), CameraError>;

    /// Stops CameraX capture for `(camera_index, mode)` immediately so the hardware camera closes.
    async fn stop_stream(&self, camera_index: u32, mode: u32);
}

/// One discrete camera capture resolution and its maximum supported frame rate.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Record))]
pub struct NativeCameraSize {
    pub width: u32,
    pub height: u32,
    pub max_fps: u32,
}

/// Static Android camera metadata discovered via `CameraManager` at startup (zero camera open).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Record))]
pub struct NativeCameraDeviceInfo {
    pub camera_index: u32,
    pub facing: u32,
    pub sensor_orientation: u32,
    pub min_width: u32,
    pub min_height: u32,
    pub max_width: u32,
    pub max_height: u32,
    pub supports_hw_zero_copy: bool,
    pub name: String,
    pub sizes: Vec<NativeCameraSize>,
}

/// Scalar frame metadata accompanying rewound Android `YUV_420_888` direct `ByteBuffer` planes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Record))]
pub struct NativeCpuFrameMeta {
    pub camera_index: u32,
    pub stride_y: u32,
    pub stride_u: u32,
    pub stride_v: u32,
    pub uv_pixel_stride: u32,
    pub src_width: u32,
    pub src_height: u32,
    pub rotation_deg: u32,
    pub mirror_h: bool,
    pub timestamp_ns: i64,
}

/// Maps wire `CAM_PIXFMT_*` constants to `asl_libyuv::OutputPixelFormat`.
pub fn pixfmt_to_libyuv(pixfmt: u32) -> Option<OutputPixelFormat> {
    match pixfmt {
        CAM_PIXFMT_NV12 => Some(OutputPixelFormat::Nv12),
        CAM_PIXFMT_YU12 => Some(OutputPixelFormat::Yu12),
        CAM_PIXFMT_YUYV => Some(OutputPixelFormat::Yuyv),
        _ => None,
    }
}

/// Computes the minimum tightly-packed output byte length for `(pixfmt, width, height)`.
pub fn expected_frame_bytes(pixfmt: u32, width: u32, height: u32) -> asl_dbus::Result<usize> {
    let fmt = pixfmt_to_libyuv(pixfmt).ok_or_else(|| errno_to_dbus(Errno::EINVAL))?;
    let layout = fmt
        .layout(width as usize, height as usize)
        .map_err(|_| errno_to_dbus(Errno::EINVAL))?;
    Ok(layout.bytes_written)
}

/// Converts discovered camera metadata into the `dev.asl.Camera1.ListCameras` wire tuple slice.
pub fn devices_to_wire(devices: &[NativeCameraDeviceInfo]) -> Vec<CameraDeviceWire> {
    devices
        .iter()
        .map(|dev| {
            let flags = if dev.supports_hw_zero_copy {
                CAM_CAP_FLAG_HW_ZERO_COPY
            } else {
                0
            };
            let sizes: Vec<CameraSizeWire> = dev
                .sizes
                .iter()
                .map(|s| (s.width, s.height, s.max_fps))
                .collect();
            (
                dev.camera_index,
                dev.facing,
                dev.sensor_orientation,
                dev.max_width,
                dev.max_height,
                dev.min_width,
                dev.min_height,
                flags,
                dev.name.clone(),
                sizes,
            )
        })
        .collect()
}
