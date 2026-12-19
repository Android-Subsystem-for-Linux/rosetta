//! Wire protocol encoding and shared UniFFI data types for `CodecTrade`.
//!
//! All opcodes, codec IDs, flags, color constants, and wire layouts are single-sourced from
//! `//contracts/abi/video`.

use asl_media::egl_blitter::ColorMatrix;
use zerocopy::IntoBytes;

pub use asl_abi_video::{
    CODEC_AV1, CODEC_FLAG_10BIT_P010, CODEC_FLAG_LOW_LATENCY, CODEC_H264, CODEC_HEVC, CODEC_VP8,
    CODEC_VP9, COLOR_RANGE_FULL, COLOR_RANGE_LIMITED, COLOR_STANDARD_BT601_NTSC,
    COLOR_STANDARD_BT601_PAL, COLOR_STANDARD_BT709, COLOR_STANDARD_BT2020, COLOR_TRANSFER_HLG,
    COLOR_TRANSFER_LINEAR, COLOR_TRANSFER_SDR_VIDEO, COLOR_TRANSFER_ST2084, ENC_BITRATE_MODE_CBR,
    ENC_BITRATE_MODE_VBR, ENC_CAP_FLAG_CBR, ENC_CAP_FLAG_LOW_LATENCY, ENC_CAP_FLAG_VBR,
    ENC_INPUT_FLAG_FORCE_KEYFRAME, ENC_INPUT_FLAG_HAS_FENCE, ENC_INPUT_KIND_AHB_POOL,
    ENC_INPUT_KIND_LOCAL_FRAME, ENC_INPUT_KIND_MEMFD, ENC_OUTPUT_FLAG_CODEC_CONFIG,
    ENC_OUTPUT_FLAG_EOS, ENC_OUTPUT_FLAG_KEYFRAME, ENC_PARAM_BITRATE, ENC_PARAM_FORCE_KEYFRAME,
    ENC_PARAM_FPS, PIXFMT_ABGR32, PIXFMT_ARGB32, PIXFMT_NV12, PIXFMT_NV12M, PIXFMT_P010,
    PIXFMT_XBGR32, PIXFMT_XRGB32, VIDEO_CMD_ATTACH_AHB_CONSUMER, VIDEO_CMD_ATTACH_AHB_PRODUCER,
    VIDEO_CMD_CREATE, VIDEO_CMD_DESTROY, VIDEO_CMD_DRAIN, VIDEO_CMD_FLUSH, VIDEO_CMD_LEASE_FRAME,
    VIDEO_CMD_QUERY_CAPS, VIDEO_CMD_QUEUE_CAPTURE, VIDEO_CMD_QUEUE_INPUT, VIDEO_CMD_READ_FRAME,
    VIDEO_CMD_RELEASE_CAPTURE, VIDEO_CREATE_FLAG_10BIT, VIDEO_CREATE_FLAG_CPU_READABLE,
    VIDEO_ENC_CMD_CREATE, VIDEO_ENC_CMD_DESTROY, VIDEO_ENC_CMD_DRAIN, VIDEO_ENC_CMD_FLUSH,
    VIDEO_ENC_CMD_QUERY_CAPS, VIDEO_ENC_CMD_QUEUE_CAPTURE, VIDEO_ENC_CMD_QUEUE_INPUT,
    VIDEO_ENC_CMD_REGISTER_CAPTURE_SLOT, VIDEO_ENC_CMD_REGISTER_OUTPUT_SLOT,
    VIDEO_ENC_CMD_SET_PARAMS, VIDEO_ENC_EVT_INPUT_DONE, VIDEO_ENC_EVT_OUTPUT_READY, VIDEO_EVT_EOS,
    VIDEO_EVT_ERROR, VIDEO_EVT_INPUT_DONE, VIDEO_EVT_OUTPUT_READY, VIDEO_EVT_SOURCE_CHANGE,
    VIDEO_INPUT_FLAG_CONFIG, VIDEO_INPUT_FLAG_EOS, VIDEO_INPUT_FLAG_KEYFRAME, VIDEO_RESP_CAPS,
    VIDEO_RESP_ENC_CAPS, VIDEO_RESP_LEASE_FRAME, VIDEO_RESP_OK, VIDEO_RESP_PEER_ID,
    VideoCodecCapWire, VideoCreateReq, VideoEncCapWire, VideoEncCreateReq, VideoEncEvtInputDone,
    VideoEncEvtOutputReady, VideoEncQueueInputReq, VideoEncRegisterSlotReq, VideoEncSetParamsReq,
    VideoEvtError, VideoEvtInputDone, VideoEvtOutputReady, VideoEvtSourceChange,
    VideoLeaseFrameReq, VideoMsgHeader, VideoQueueInputReq, VideoRespCapsHeader,
    VideoRespLeaseFrame, VideoRespOk, VideoRespPeerId, VideoSlotReq,
};

/// V4L2 / DRM fourcc for contiguous 8-bit NV12 (`'NV12'`).
pub const FOURCC_NV12: u32 = u32::from_le_bytes(*b"NV12");
/// V4L2 / DRM fourcc for 10-bit P010 (`'P010'`).
pub const FOURCC_P010: u32 = u32::from_le_bytes(*b"P010");

// Android NDK `ADataSpace` bitfields (data_space.h, API 29+).
const STANDARD_BT709: i32 = 1 << 16;
const STANDARD_BT601_625: i32 = 2 << 16;
const STANDARD_BT601_525: i32 = 4 << 16;
const STANDARD_BT2020: i32 = 6 << 16;

const TRANSFER_LINEAR: i32 = 1 << 22;
const TRANSFER_SMPTE_170M: i32 = 3 << 22;
const TRANSFER_ST2084: i32 = 7 << 22;
const TRANSFER_HLG: i32 = 8 << 22;

const RANGE_FULL: i32 = 1 << 27;
const RANGE_LIMITED: i32 = 2 << 27;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(target_os = "android", derive(uniffi::Enum))]
pub enum NativeVideoCodec {
    H264,
    Hevc,
    Vp8,
    Vp9,
    Av1,
}

impl NativeVideoCodec {
    pub const fn wire_id(self) -> u32 {
        match self {
            Self::H264 => CODEC_H264,
            Self::Hevc => CODEC_HEVC,
            Self::Vp8 => CODEC_VP8,
            Self::Vp9 => CODEC_VP9,
            Self::Av1 => CODEC_AV1,
        }
    }

    pub const fn from_wire_id(id: u32) -> Option<Self> {
        match id {
            CODEC_H264 => Some(Self::H264),
            CODEC_HEVC => Some(Self::Hevc),
            CODEC_VP8 => Some(Self::Vp8),
            CODEC_VP9 => Some(Self::Vp9),
            CODEC_AV1 => Some(Self::Av1),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Record))]
pub struct NativeVideoCodecCap {
    pub codec: NativeVideoCodec,
    pub max_width: u32,
    pub max_height: u32,
    pub ten_bit_p010: bool,
    pub low_latency: bool,
}

impl NativeVideoCodecCap {
    pub const fn wire_flags(self) -> u32 {
        let mut flags = 0u32;
        if self.ten_bit_p010 {
            flags |= CODEC_FLAG_10BIT_P010;
        }
        if self.low_latency {
            flags |= CODEC_FLAG_LOW_LATENCY;
        }
        flags
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Record))]
pub struct NativeVideoEncoderCap {
    pub codec: NativeVideoCodec,
    pub codec_name: String,
    pub min_width: u32,
    pub max_width: u32,
    pub min_height: u32,
    pub max_height: u32,
    pub width_alignment: u32,
    pub height_alignment: u32,
    pub max_bitrate: u32,
    pub max_fps: u32,
    pub cbr_supported: bool,
    pub vbr_supported: bool,
    pub low_latency: bool,
}

impl NativeVideoEncoderCap {
    pub const fn wire_flags(&self) -> u32 {
        let mut flags = 0u32;
        if self.cbr_supported {
            flags |= ENC_CAP_FLAG_CBR;
        }
        if self.vbr_supported {
            flags |= ENC_CAP_FLAG_VBR;
        }
        if self.low_latency {
            flags |= ENC_CAP_FLAG_LOW_LATENCY;
        }
        flags
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Record))]
pub struct NativeVideoInputMeta {
    pub size: i32,
    pub pts_us: i64,
    pub flags: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Enum))]
pub enum NativeCodecEvent {
    IdleChanged { idle: bool },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ColorMeta {
    pub standard: u32,
    pub transfer: u32,
    pub range: u32,
}

impl ColorMeta {
    /// Converts Android `MediaFormat` `KEY_COLOR_*` triples into an Android `ADataSpace` bitmask.
    pub fn to_android_dataspace(self, width: i32, height: i32) -> i32 {
        let std_bits = match self.standard {
            COLOR_STANDARD_BT709 => STANDARD_BT709,
            COLOR_STANDARD_BT601_PAL => STANDARD_BT601_625,
            COLOR_STANDARD_BT601_NTSC => STANDARD_BT601_525,
            COLOR_STANDARD_BT2020 => STANDARD_BT2020,
            _ if width >= 1280 || height >= 720 => STANDARD_BT709,
            _ => STANDARD_BT601_525,
        };
        let xfer_bits = match self.transfer {
            COLOR_TRANSFER_LINEAR => TRANSFER_LINEAR,
            COLOR_TRANSFER_ST2084 => TRANSFER_ST2084,
            COLOR_TRANSFER_HLG => TRANSFER_HLG,
            _ => TRANSFER_SMPTE_170M,
        };
        let range_bits = match self.range {
            COLOR_RANGE_FULL => RANGE_FULL,
            _ => RANGE_LIMITED,
        };
        std_bits | xfer_bits | range_bits
    }

    /// Maps V4L2/MediaFormat color standard & range into an `EglBlitter` NV12 conversion matrix.
    pub fn to_color_matrix(self, width: u32, height: u32) -> ColorMatrix {
        let is_bt709 = match self.standard {
            COLOR_STANDARD_BT709 | COLOR_STANDARD_BT2020 => true,
            COLOR_STANDARD_BT601_PAL | COLOR_STANDARD_BT601_NTSC => false,
            _ => width >= 1280 || height >= 720,
        };
        let full = self.range == COLOR_RANGE_FULL;
        match (is_bt709, full) {
            (true, true) => ColorMatrix::Bt709Full,
            (true, false) => ColorMatrix::Bt709Limited,
            (false, true) => ColorMatrix::Bt601Full,
            (false, false) => ColorMatrix::Bt601Limited,
        }
    }
}

fn to_byte_array<const N: usize, T: IntoBytes + zerocopy::Immutable>(v: &T) -> [u8; N] {
    v.as_bytes()
        .try_into()
        .expect("wire struct size matches array length")
}

pub fn encode_resp_ok(seq: u32, status: i32) -> [u8; core::mem::size_of::<VideoRespOk>()] {
    to_byte_array(&VideoRespOk {
        opcode: VIDEO_RESP_OK,
        seq,
        status,
        reserved: 0,
    })
}

pub fn encode_resp_caps(seq: u32, caps: &[NativeVideoCodecCap]) -> Vec<u8> {
    let hdr = VideoRespCapsHeader {
        opcode: VIDEO_RESP_CAPS,
        seq,
        count: caps.len() as u32,
        reserved: 0,
    };
    let mut out = Vec::with_capacity(
        core::mem::size_of::<VideoRespCapsHeader>()
            + caps.len() * core::mem::size_of::<VideoCodecCapWire>(),
    );
    out.extend_from_slice(hdr.as_bytes());
    for cap in caps {
        let wire = VideoCodecCapWire {
            codec_id: cap.codec.wire_id(),
            max_width: cap.max_width,
            max_height: cap.max_height,
            flags: cap.wire_flags(),
        };
        out.extend_from_slice(wire.as_bytes());
    }
    out
}

pub fn encode_resp_enc_caps(seq: u32, caps: &[NativeVideoEncoderCap]) -> Vec<u8> {
    let hdr = VideoRespCapsHeader {
        opcode: VIDEO_RESP_ENC_CAPS,
        seq,
        count: caps.len() as u32,
        reserved: 0,
    };
    let mut out = Vec::with_capacity(
        core::mem::size_of::<VideoRespCapsHeader>()
            + caps.len() * core::mem::size_of::<VideoEncCapWire>(),
    );
    out.extend_from_slice(hdr.as_bytes());
    for cap in caps {
        let wire = VideoEncCapWire {
            codec_id: cap.codec.wire_id(),
            max_width: cap.max_width,
            max_height: cap.max_height,
            min_width: cap.min_width,
            min_height: cap.min_height,
            width_alignment: cap.width_alignment,
            height_alignment: cap.height_alignment,
            max_bitrate: cap.max_bitrate,
            max_fps: cap.max_fps,
            flags: cap.wire_flags(),
        };
        out.extend_from_slice(wire.as_bytes());
    }
    out
}

pub fn encode_resp_peer_id(
    seq: u32,
    status: i32,
    peer_id: u64,
) -> [u8; core::mem::size_of::<VideoRespPeerId>()] {
    to_byte_array(&VideoRespPeerId {
        opcode: VIDEO_RESP_PEER_ID,
        seq,
        status,
        reserved: 0,
        peer_id,
    })
}

pub fn encode_resp_lease_frame(
    seq: u32,
    status: i32,
    pool_id: u64,
    buf_id: u64,
    generation: u64,
) -> [u8; core::mem::size_of::<VideoRespLeaseFrame>()] {
    to_byte_array(&VideoRespLeaseFrame {
        opcode: VIDEO_RESP_LEASE_FRAME,
        seq,
        status,
        reserved: 0,
        pool_id,
        buf_id,
        generation,
    })
}

pub fn encode_evt_input_done(
    buf_index: u32,
    status: i32,
) -> [u8; core::mem::size_of::<VideoEvtInputDone>()] {
    to_byte_array(&VideoEvtInputDone {
        opcode: VIDEO_EVT_INPUT_DONE,
        reserved: 0,
        buf_index,
        status,
    })
}

#[derive(Clone, Copy, Debug)]
pub struct OutputReadyPayload {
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
    pub color: ColorMeta,
    pub has_fence: bool,
    pub pool_id: u64,
    pub buf_id: u64,
    pub generation: u64,
}

pub fn encode_evt_output_ready(
    p: &OutputReadyPayload,
) -> [u8; core::mem::size_of::<VideoEvtOutputReady>()] {
    to_byte_array(&VideoEvtOutputReady {
        opcode: VIDEO_EVT_OUTPUT_READY,
        reserved: 0,
        cap_index: p.cap_index,
        frame_handle: p.frame_handle,
        width: p.width,
        height: p.height,
        stride_y: p.stride_y,
        stride_uv: p.stride_uv,
        uv_offset: p.uv_offset,
        fourcc: p.fourcc,
        pts_us: p.pts_us,
        flags: p.flags,
        crop_left: p.crop_left,
        crop_top: p.crop_top,
        crop_width: p.crop_width,
        crop_height: p.crop_height,
        color_standard: p.color.standard,
        color_transfer: p.color.transfer,
        color_range: p.color.range,
        has_fence: u32::from(p.has_fence),
        pad: 0,
        pool_id: p.pool_id,
        buf_id: p.buf_id,
        generation: p.generation,
    })
}

#[derive(Clone, Copy, Debug)]
pub struct SourceChangePayload {
    pub width: u32,
    pub height: u32,
    pub crop_left: u32,
    pub crop_top: u32,
    pub crop_width: u32,
    pub crop_height: u32,
    pub fourcc: u32,
    pub color: ColorMeta,
    pub min_capture_bufs: u32,
}

pub fn encode_evt_source_change(
    p: &SourceChangePayload,
) -> [u8; core::mem::size_of::<VideoEvtSourceChange>()] {
    to_byte_array(&VideoEvtSourceChange {
        opcode: VIDEO_EVT_SOURCE_CHANGE,
        reserved: 0,
        width: p.width,
        height: p.height,
        crop_left: p.crop_left,
        crop_top: p.crop_top,
        crop_width: p.crop_width,
        crop_height: p.crop_height,
        fourcc: p.fourcc,
        color_standard: p.color.standard,
        color_transfer: p.color.transfer,
        color_range: p.color.range,
        min_capture_bufs: p.min_capture_bufs,
    })
}

pub fn encode_evt_eos() -> [u8; core::mem::size_of::<VideoMsgHeader>()] {
    to_byte_array(&VideoMsgHeader {
        opcode: VIDEO_EVT_EOS,
        seq: 0,
    })
}

pub fn encode_evt_error(errno: i32) -> [u8; core::mem::size_of::<VideoEvtError>()] {
    to_byte_array(&VideoEvtError {
        opcode: VIDEO_EVT_ERROR,
        reserved: 0,
        errno,
    })
}

pub fn encode_enc_evt_input_done(
    buf_index: u32,
    status: i32,
    has_release_fence: bool,
) -> [u8; core::mem::size_of::<VideoEncEvtInputDone>()] {
    to_byte_array(&VideoEncEvtInputDone {
        opcode: VIDEO_ENC_EVT_INPUT_DONE,
        reserved: 0,
        buf_index,
        status,
        has_release_fence: u32::from(has_release_fence),
        pad: 0,
    })
}

pub fn encode_enc_evt_output_ready(
    cap_index: u32,
    bytes_used: u32,
    flags: u32,
    pts_us: i64,
) -> [u8; core::mem::size_of::<VideoEncEvtOutputReady>()] {
    to_byte_array(&VideoEncEvtOutputReady {
        opcode: VIDEO_ENC_EVT_OUTPUT_READY,
        reserved: 0,
        cap_index,
        bytes_used,
        flags,
        pad: 0,
        pts_us,
    })
}

#[cfg(test)]
#[path = "protocol_tests.rs"]
mod tests;
