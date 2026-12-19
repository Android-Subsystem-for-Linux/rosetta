//! Wire codecs and shared domain descriptors matching `contracts/abi/camera` and Sentry's
//! `/dev/video0..N` V4L2 camera capture client (`camera_client.go`).

use std::io;

use asl_abi_camera::{
    CAM_CAP_FLAG_HW_ZERO_COPY, CAM_EVT_ERROR, CAM_EVT_FRAME_READY, CAM_MAX_SIZES, CAM_NAME_LEN,
    CAM_PIXFMT_NV12, CAM_PIXFMT_YU12, CAM_PIXFMT_YUYV, CAM_RESP_CAMERAS, CAM_RESP_LEASE,
    CAM_RESP_OK, CAM_RESP_PEER_ID, CamDeviceInfoWire, CamEvtError, CamEvtFrameReady, CamRespLease,
    CamRespListHeader, CamRespOk, CamRespPeerId, CamSizeWire,
};
use asl_libyuv::OutputPixelFormat;
use zerocopy::IntoBytes;

/// Maximum cameras encoded into a single `CAM_RESP_CAMERAS` packet (`16 + 32 * 216 = 6928 <= 8192`).
pub const MAX_WIRE_CAMERAS: usize = 32;

/// Maximum per-client capture buffer slots matching V4L2 `maxQueueSlots`.
pub const MAX_CLIENT_SLOTS: u32 = 32;

/// Explicit Linux errno values used on the wire across Linux, Android, and macOS host tests.
pub const LINUX_ENOENT: i32 = 2;
pub const LINUX_EIO: i32 = 5;
pub const LINUX_ENOMEM: i32 = 12;
pub const LINUX_EACCES: i32 = 13;
pub const LINUX_EBUSY: i32 = 16;
pub const LINUX_ENODEV: i32 = 19;
pub const LINUX_EINVAL: i32 = 22;
pub const LINUX_EPIPE: i32 = 32;
pub const LINUX_EOPNOTSUPP: i32 = 95;

/// Key uniquely identifying one active host camera capture pipeline `(camera_index, mode)`.
pub type StreamKey = (u32, u32);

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
pub fn expected_frame_bytes(pixfmt: u32, width: u32, height: u32) -> Result<usize, i32> {
    let fmt = pixfmt_to_libyuv(pixfmt).ok_or(-LINUX_EINVAL)?;
    let layout = fmt
        .layout(width as usize, height as usize)
        .map_err(|_| -LINUX_EINVAL)?;
    Ok(layout.bytes_written)
}

/// Maps an `io::Error` from AHB transport or socket operations to a negative Linux errno.
pub fn io_error_to_neg_errno(err: &io::Error) -> i32 {
    match err.kind() {
        io::ErrorKind::NotConnected | io::ErrorKind::NotFound => -LINUX_ENOENT,
        io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset => -LINUX_EPIPE,
        io::ErrorKind::PermissionDenied => -LINUX_EACCES,
        io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData => -LINUX_EINVAL,
        io::ErrorKind::OutOfMemory => -LINUX_ENOMEM,
        io::ErrorKind::AlreadyExists => -LINUX_EBUSY,
        _ => -LINUX_EIO,
    }
}

/// Encodes `CAM_RESP_OK` (16 bytes).
pub fn encode_resp_ok(seq: u32, status: i32) -> Vec<u8> {
    CamRespOk {
        opcode: CAM_RESP_OK,
        seq,
        status,
        reserved: 0,
    }
    .as_bytes()
    .to_vec()
}

/// Encodes `CAM_RESP_PEER_ID` (24 bytes).
pub fn encode_resp_peer_id(seq: u32, status: i32, peer_id: u64) -> Vec<u8> {
    CamRespPeerId {
        opcode: CAM_RESP_PEER_ID,
        seq,
        status,
        reserved: 0,
        peer_id,
    }
    .as_bytes()
    .to_vec()
}

/// Encodes `CAM_RESP_LEASE` (48 bytes).
pub fn encode_resp_lease(
    seq: u32,
    status: i32,
    pool_id: u64,
    buf_id: u64,
    generation: u64,
    width: u32,
    height: u32,
) -> Vec<u8> {
    CamRespLease {
        opcode: CAM_RESP_LEASE,
        seq,
        status,
        reserved: 0,
        pool_id,
        buf_id,
        generation,
        width,
        height,
    }
    .as_bytes()
    .to_vec()
}

/// Encodes `CAM_RESP_CAMERAS` header followed by `count` `CamDeviceInfoWire` records.
pub fn encode_list_cameras(seq: u32, devices: &[NativeCameraDeviceInfo]) -> Vec<u8> {
    let count = devices.len().min(MAX_WIRE_CAMERAS);
    let total = size_of::<CamRespListHeader>() + count * size_of::<CamDeviceInfoWire>();
    let mut out = Vec::with_capacity(total);
    let hdr = CamRespListHeader {
        opcode: CAM_RESP_CAMERAS,
        seq,
        count: count as u32,
        reserved: 0,
    };
    out.extend_from_slice(hdr.as_bytes());

    for dev in &devices[..count] {
        let mut name = [0u8; CAM_NAME_LEN];
        let raw_name = dev.name.as_bytes();
        let copy_len = raw_name.len().min(CAM_NAME_LEN - 1);
        name[..copy_len].copy_from_slice(&raw_name[..copy_len]);

        let mut sizes = [CamSizeWire {
            width: 0,
            height: 0,
            max_fps: 0,
        }; CAM_MAX_SIZES];
        let num_sizes = dev.sizes.len().min(CAM_MAX_SIZES);
        for (dst, src) in sizes[..num_sizes].iter_mut().zip(&dev.sizes[..num_sizes]) {
            *dst = CamSizeWire {
                width: src.width,
                height: src.height,
                max_fps: src.max_fps,
            };
        }

        let flags = if dev.supports_hw_zero_copy {
            CAM_CAP_FLAG_HW_ZERO_COPY
        } else {
            0
        };
        let wire = CamDeviceInfoWire {
            camera_index: dev.camera_index,
            facing: dev.facing,
            sensor_orientation: dev.sensor_orientation,
            max_width: dev.max_width,
            max_height: dev.max_height,
            min_width: dev.min_width,
            min_height: dev.min_height,
            num_sizes: num_sizes as u32,
            flags,
            reserved: 0,
            name,
            sizes,
        };
        out.extend_from_slice(wire.as_bytes());
    }
    out
}

/// Parameters for encoding a `CAM_EVT_FRAME_READY` notification packet.
#[derive(Clone, Copy, Debug)]
pub struct FrameReadyParams {
    pub slot_index: u32,
    pub bytes_used: u32,
    pub width: u32,
    pub height: u32,
    pub stride_y: u32,
    pub stride_uv: u32,
    pub uv_offset: u32,
    pub sequence: u32,
    pub timestamp_ns: i64,
    pub pool_id: u64,
    pub buf_id: u64,
    pub generation: u64,
    pub has_fence: bool,
}

/// Encodes `CAM_EVT_FRAME_READY` (80 bytes).
pub fn encode_evt_frame_ready(p: FrameReadyParams) -> Vec<u8> {
    CamEvtFrameReady {
        opcode: CAM_EVT_FRAME_READY,
        reserved: 0,
        slot_index: p.slot_index,
        bytes_used: p.bytes_used,
        width: p.width,
        height: p.height,
        stride_y: p.stride_y,
        stride_uv: p.stride_uv,
        uv_offset: p.uv_offset,
        sequence: p.sequence,
        timestamp_ns: p.timestamp_ns,
        pool_id: p.pool_id,
        buf_id: p.buf_id,
        generation: p.generation,
        has_fence: u32::from(p.has_fence),
        pad: 0,
    }
    .as_bytes()
    .to_vec()
}

/// Encodes `CAM_EVT_ERROR` (12 bytes).
pub fn encode_evt_error(neg_errno: i32) -> Vec<u8> {
    CamEvtError {
        opcode: CAM_EVT_ERROR,
        reserved: 0,
        errno: neg_errno,
    }
    .as_bytes()
    .to_vec()
}
