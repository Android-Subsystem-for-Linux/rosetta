#![no_std]
#![forbid(unsafe_code)]

//! Sentry `/dev/video32`（硬解）与 `/dev/video33`（硬编）V4L2 M2M 驱动与独立宿主
//! `CodecTrade`（`<dataDir>/run/codec/video`，`AF_UNIX` + `SOCK_SEQPACKET`）之间的唯一线协议契约。
//! Go 侧常量与偏移由 `//tools/abi-codegen video-go` 在编译期生成。

pub const CODEC_H264: u32 = 1;
pub const CODEC_HEVC: u32 = 2;
pub const CODEC_VP8: u32 = 3;
pub const CODEC_VP9: u32 = 4;
pub const CODEC_AV1: u32 = 5;

pub const PIXFMT_NV12: u32 = 1;
pub const PIXFMT_P010: u32 = 2;
pub const PIXFMT_NV12M: u32 = 3;
pub const PIXFMT_ABGR32: u32 = 4;
pub const PIXFMT_XBGR32: u32 = 5;
pub const PIXFMT_ARGB32: u32 = 6;
pub const PIXFMT_XRGB32: u32 = 7;

pub const CODEC_FLAG_10BIT_P010: u32 = 1 << 0;
pub const CODEC_FLAG_LOW_LATENCY: u32 = 1 << 1;

pub const ENC_CAP_FLAG_CBR: u32 = 1 << 0;
pub const ENC_CAP_FLAG_VBR: u32 = 1 << 1;
pub const ENC_CAP_FLAG_LOW_LATENCY: u32 = 1 << 2;

pub const ENC_INPUT_KIND_MEMFD: u32 = 0;
pub const ENC_INPUT_KIND_LOCAL_FRAME: u32 = 1;
pub const ENC_INPUT_KIND_AHB_POOL: u32 = 2;

pub const ENC_BITRATE_MODE_VBR: u32 = 0;
pub const ENC_BITRATE_MODE_CBR: u32 = 1;

pub const ENC_INPUT_FLAG_FORCE_KEYFRAME: u32 = 1 << 0;
pub const ENC_INPUT_FLAG_HAS_FENCE: u32 = 1 << 1;

pub const ENC_OUTPUT_FLAG_KEYFRAME: u32 = 1 << 0;
pub const ENC_OUTPUT_FLAG_CODEC_CONFIG: u32 = 1 << 1;
pub const ENC_OUTPUT_FLAG_EOS: u32 = 1 << 2;

pub const ENC_PARAM_BITRATE: u32 = 1 << 0;
pub const ENC_PARAM_FORCE_KEYFRAME: u32 = 1 << 1;
pub const ENC_PARAM_FPS: u32 = 1 << 2;

pub const VIDEO_CREATE_FLAG_CPU_READABLE: u32 = 1 << 0;
pub const VIDEO_CREATE_FLAG_10BIT: u32 = 1 << 1;

pub const VIDEO_INPUT_FLAG_KEYFRAME: u32 = 1 << 0;
pub const VIDEO_INPUT_FLAG_CONFIG: u32 = 1 << 1;
pub const VIDEO_INPUT_FLAG_EOS: u32 = 1 << 2;

// Decoder opcodes.
pub const VIDEO_CMD_QUERY_CAPS: u32 = 0x0501;
pub const VIDEO_CMD_CREATE: u32 = 0x0502;
pub const VIDEO_CMD_QUEUE_INPUT: u32 = 0x0503;
pub const VIDEO_CMD_QUEUE_CAPTURE: u32 = 0x0504;
pub const VIDEO_CMD_RELEASE_CAPTURE: u32 = 0x0505;
pub const VIDEO_CMD_FLUSH: u32 = 0x0506;
pub const VIDEO_CMD_DRAIN: u32 = 0x0507;
pub const VIDEO_CMD_READ_FRAME: u32 = 0x0508;
pub const VIDEO_CMD_DESTROY: u32 = 0x0509;

// Cross-process persistent AHB pool brokering opcodes.
pub const VIDEO_CMD_ATTACH_AHB_CONSUMER: u32 = 0x0510;
pub const VIDEO_CMD_LEASE_FRAME: u32 = 0x0511;
pub const VIDEO_CMD_ATTACH_AHB_PRODUCER: u32 = 0x0512;

// Encoder opcodes.
pub const VIDEO_ENC_CMD_QUERY_CAPS: u32 = 0x0521;
pub const VIDEO_ENC_CMD_CREATE: u32 = 0x0522;
pub const VIDEO_ENC_CMD_REGISTER_OUTPUT_SLOT: u32 = 0x0523;
pub const VIDEO_ENC_CMD_REGISTER_CAPTURE_SLOT: u32 = 0x0524;
pub const VIDEO_ENC_CMD_QUEUE_INPUT: u32 = 0x0525;
pub const VIDEO_ENC_CMD_QUEUE_CAPTURE: u32 = 0x0526;
pub const VIDEO_ENC_CMD_SET_PARAMS: u32 = 0x0527;
pub const VIDEO_ENC_CMD_DRAIN: u32 = 0x0528;
pub const VIDEO_ENC_CMD_FLUSH: u32 = 0x0529;
pub const VIDEO_ENC_CMD_DESTROY: u32 = 0x052A;

pub const VIDEO_RESP_OK: u32 = 0x3500;
pub const VIDEO_RESP_CAPS: u32 = 0x3501;
pub const VIDEO_RESP_PEER_ID: u32 = 0x3510;
pub const VIDEO_RESP_LEASE_FRAME: u32 = 0x3511;
pub const VIDEO_RESP_ENC_CAPS: u32 = 0x3521;

pub const VIDEO_EVT_INPUT_DONE: u32 = 0x4501;
pub const VIDEO_EVT_OUTPUT_READY: u32 = 0x4502;
pub const VIDEO_EVT_SOURCE_CHANGE: u32 = 0x4503;
pub const VIDEO_EVT_EOS: u32 = 0x4504;
pub const VIDEO_EVT_ERROR: u32 = 0x4505;
pub const VIDEO_ENC_EVT_INPUT_DONE: u32 = 0x4521;
pub const VIDEO_ENC_EVT_OUTPUT_READY: u32 = 0x4522;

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
pub struct VideoEncCapWire {
    pub codec_id: u32,
    pub max_width: u32,
    pub max_height: u32,
    pub min_width: u32,
    pub min_height: u32,
    pub width_alignment: u32,
    pub height_alignment: u32,
    pub max_bitrate: u32,
    pub max_fps: u32,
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
pub struct VideoRespPeerId {
    pub opcode: u32,
    pub seq: u32,
    pub status: i32,
    pub reserved: u32,
    pub peer_id: u64,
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
pub struct VideoLeaseFrameReq {
    pub opcode: u32,
    pub seq: u32,
    pub frame_handle: u32,
    pub reserved: u32,
    pub peer_id: u64,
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
pub struct VideoRespLeaseFrame {
    pub opcode: u32,
    pub seq: u32,
    pub status: i32,
    pub reserved: u32,
    pub pool_id: u64,
    pub buf_id: u64,
    pub generation: u64,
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
pub struct VideoEncCreateReq {
    pub opcode: u32,
    pub seq: u32,
    pub codec_id: u32,
    pub pixfmt: u32,
    pub width: u32,
    pub height: u32,
    pub stride_y: u32,
    pub stride_uv: u32,
    pub uv_offset: u32,
    pub bitrate: u32,
    pub bitrate_mode: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub gop_size: u32,
    pub profile: u32,
    pub level: u32,
    pub prepend_sps_pps: u32,
    pub color_standard: u32,
    pub color_transfer: u32,
    pub color_range: u32,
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
pub struct VideoEncRegisterSlotReq {
    pub opcode: u32,
    pub seq: u32,
    pub slot_index: u32,
    pub size: u32,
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
pub struct VideoEncQueueInputReq {
    pub opcode: u32,
    pub seq: u32,
    pub buf_index: u32,
    pub input_kind: u32,
    pub length: u32,
    pub stride_y: u32,
    pub stride_uv: u32,
    pub uv_offset: u32,
    pub pixfmt: u32,
    pub flags: u32,
    pub pts_us: i64,
    pub local_frame_handle: u32,
    pub reserved: u32,
    pub peer_channel_id: u64,
    pub pool_id: u64,
    pub buf_id: u64,
    pub generation: u64,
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
pub struct VideoEncSetParamsReq {
    pub opcode: u32,
    pub seq: u32,
    pub mask: u32,
    pub bitrate: u32,
    pub force_keyframe: u32,
    pub fps_num: u32,
    pub fps_den: u32,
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
pub struct VideoEncEvtInputDone {
    pub opcode: u32,
    pub reserved: u32,
    pub buf_index: u32,
    pub status: i32,
    pub has_release_fence: u32,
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
pub struct VideoEncEvtOutputReady {
    pub opcode: u32,
    pub reserved: u32,
    pub cap_index: u32,
    pub bytes_used: u32,
    pub flags: u32,
    pub pad: u32,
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
    pub pool_id: u64,
    pub buf_id: u64,
    pub generation: u64,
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
const _: () = assert!(core::mem::size_of::<VideoEncCapWire>() == 40);
const _: () = assert!(core::mem::size_of::<VideoCreateReq>() == 28);
const _: () = assert!(core::mem::size_of::<VideoQueueInputReq>() == 32);
const _: () = assert!(core::mem::size_of::<VideoSlotReq>() == 12);
const _: () = assert!(core::mem::size_of::<VideoRespPeerId>() == 24);
const _: () = assert!(core::mem::size_of::<VideoLeaseFrameReq>() == 24);
const _: () = assert!(core::mem::size_of::<VideoRespLeaseFrame>() == 40);
const _: () = assert!(core::mem::size_of::<VideoEncCreateReq>() == 80);
const _: () = assert!(core::mem::size_of::<VideoEncRegisterSlotReq>() == 16);
const _: () = assert!(core::mem::size_of::<VideoEncQueueInputReq>() == 88);
const _: () = assert!(core::mem::size_of::<VideoEncSetParamsReq>() == 28);
const _: () = assert!(core::mem::size_of::<VideoEvtInputDone>() == 16);
const _: () = assert!(core::mem::size_of::<VideoEncEvtInputDone>() == 24);
const _: () = assert!(core::mem::size_of::<VideoEncEvtOutputReady>() == 32);
const _: () = assert!(core::mem::size_of::<VideoEvtOutputReady>() == 112);
const _: () = assert!(core::mem::size_of::<VideoEvtSourceChange>() == 52);
const _: () = assert!(core::mem::size_of::<VideoEvtError>() == 12);
