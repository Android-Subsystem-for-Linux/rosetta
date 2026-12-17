#![no_std]
#![forbid(unsafe_code)]

//! Sentry `/dev/video0` V4L2 M2M 驱动与宿主 `DisplayTrade` 硬件视频解码器
//! （`<socketDir>/video`，`AF_UNIX` + `SOCK_SEQPACKET`）之间的唯一线协议契约。
//! Go 侧常量与偏移由 `//tools/abi-codegen video-go` 在编译期生成。

pub const CODEC_H264: u32 = 1;
pub const CODEC_HEVC: u32 = 2;
pub const CODEC_VP8: u32 = 3;
pub const CODEC_VP9: u32 = 4;
pub const CODEC_AV1: u32 = 5;

pub const PIXFMT_NV12: u32 = 1;
pub const PIXFMT_P010: u32 = 2;

pub const CODEC_FLAG_10BIT_P010: u32 = 1 << 0;
pub const CODEC_FLAG_LOW_LATENCY: u32 = 1 << 1;

pub const VIDEO_CREATE_FLAG_CPU_READABLE: u32 = 1 << 0;
pub const VIDEO_CREATE_FLAG_10BIT: u32 = 1 << 1;

pub const VIDEO_INPUT_FLAG_KEYFRAME: u32 = 1 << 0;
pub const VIDEO_INPUT_FLAG_CONFIG: u32 = 1 << 1;
pub const VIDEO_INPUT_FLAG_EOS: u32 = 1 << 2;

pub const VIDEO_CMD_QUERY_CAPS: u32 = 0x0501;
pub const VIDEO_CMD_CREATE: u32 = 0x0502;
pub const VIDEO_CMD_QUEUE_INPUT: u32 = 0x0503;
pub const VIDEO_CMD_QUEUE_CAPTURE: u32 = 0x0504;
pub const VIDEO_CMD_RELEASE_CAPTURE: u32 = 0x0505;
pub const VIDEO_CMD_FLUSH: u32 = 0x0506;
pub const VIDEO_CMD_DRAIN: u32 = 0x0507;
pub const VIDEO_CMD_READ_FRAME: u32 = 0x0508;
pub const VIDEO_CMD_DESTROY: u32 = 0x0509;

pub const VIDEO_RESP_OK: u32 = 0x3500;
pub const VIDEO_RESP_CAPS: u32 = 0x3501;

pub const VIDEO_EVT_INPUT_DONE: u32 = 0x4501;
pub const VIDEO_EVT_OUTPUT_READY: u32 = 0x4502;
pub const VIDEO_EVT_SOURCE_CHANGE: u32 = 0x4503;
pub const VIDEO_EVT_EOS: u32 = 0x4504;
pub const VIDEO_EVT_ERROR: u32 = 0x4505;

// Android MediaFormat.KEY_COLOR_* integer constants.
pub const COLOR_STANDARD_BT709: u32 = 1;
pub const COLOR_STANDARD_BT601_PAL: u32 = 2;
pub const COLOR_STANDARD_BT601_NTSC: u32 = 4;
pub const COLOR_STANDARD_BT2020: u32 = 6;

pub const COLOR_TRANSFER_LINEAR: u32 = 1;
pub const COLOR_TRANSFER_SDR_VIDEO: u32 = 3;
pub const COLOR_TRANSFER_ST2084: u32 = 6;
pub const COLOR_TRANSFER_HLG: u32 = 7;

pub const COLOR_RANGE_FULL: u32 = 1;
pub const COLOR_RANGE_LIMITED: u32 = 2;

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct VideoMsgHeader {
    pub opcode: u32,
    pub seq: u32,
}

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct VideoRespOk {
    pub opcode: u32,
    pub seq: u32,
    pub status: i32,
    pub reserved: u32,
}

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct VideoRespCapsHeader {
    pub opcode: u32,
    pub seq: u32,
    pub count: u32,
    pub reserved: u32,
}

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct VideoCodecCapWire {
    pub codec_id: u32,
    pub max_width: u32,
    pub max_height: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct VideoCreateReq {
    pub opcode: u32,
    pub seq: u32,
    pub codec_id: u32,
    pub width: u32,
    pub height: u32,
    pub pool_size: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct VideoQueueInputReq {
    pub opcode: u32,
    pub seq: u32,
    pub buf_index: u32,
    pub offset: u32,
    pub length: u32,
    pub flags: u32,
    pub pts_us: i64,
}

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct VideoSlotReq {
    pub opcode: u32,
    pub seq: u32,
    pub index_or_handle: u32,
}

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct VideoEvtInputDone {
    pub opcode: u32,
    pub reserved: u32,
    pub buf_index: u32,
    pub status: i32,
}

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct VideoEvtOutputReady {
    pub opcode: u32,
    pub reserved: u32,
    pub cap_index: u32,
    pub frame_handle: u32,
    pub width: u32,
    pub height: u32,
    pub stride_y: u32,
    pub stride_uv: u32,
    pub uv_offset: u32,
    pub fourcc: u32,
    pub pts_us: i64,
    pub flags: u32,
    pub crop_left: u32,
    pub crop_top: u32,
    pub crop_width: u32,
    pub crop_height: u32,
    pub color_standard: u32,
    pub color_transfer: u32,
    pub color_range: u32,
    pub has_fence: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct VideoEvtSourceChange {
    pub opcode: u32,
    pub reserved: u32,
    pub width: u32,
    pub height: u32,
    pub crop_left: u32,
    pub crop_top: u32,
    pub crop_width: u32,
    pub crop_height: u32,
    pub fourcc: u32,
    pub color_standard: u32,
    pub color_transfer: u32,
    pub color_range: u32,
    pub min_capture_bufs: u32,
}

#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::KnownLayout,
    zerocopy::Immutable,
)]
pub struct VideoEvtError {
    pub opcode: u32,
    pub reserved: u32,
    pub errno: i32,
}

const _: () = assert!(core::mem::size_of::<VideoMsgHeader>() == 8);
const _: () = assert!(core::mem::size_of::<VideoRespOk>() == 16);
const _: () = assert!(core::mem::size_of::<VideoRespCapsHeader>() == 16);
const _: () = assert!(core::mem::size_of::<VideoCodecCapWire>() == 16);
const _: () = assert!(core::mem::size_of::<VideoCreateReq>() == 28);
const _: () = assert!(core::mem::size_of::<VideoQueueInputReq>() == 32);
const _: () = assert!(core::mem::size_of::<VideoSlotReq>() == 12);
const _: () = assert!(core::mem::size_of::<VideoEvtInputDone>() == 16);
const _: () = assert!(core::mem::size_of::<VideoEvtOutputReady>() == 88);
const _: () = assert!(core::mem::size_of::<VideoEvtSourceChange>() == 52);
const _: () = assert!(core::mem::size_of::<VideoEvtError>() == 12);
