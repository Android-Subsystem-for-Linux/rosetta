//! Shared domain descriptors, UniFFI data types, and D-Bus wire conversions for `CodecService`.
//!
//! All codec IDs, flags, color constants, and P2P D-Bus interface signatures are single-sourced
//! from `//contracts/dbus` (`dev.asl.Codec1`).

use asl_media::egl_blitter::ColorMatrix;

pub use asl_dbus_contracts::codec::{
    CODEC_AV1, CODEC_FLAG_10BIT_P010, CODEC_FLAG_LOW_LATENCY, CODEC_H264, CODEC_HEVC, CODEC_VP8,
    CODEC_VP9, COLOR_RANGE_FULL, COLOR_RANGE_LIMITED, COLOR_STANDARD_BT601_NTSC,
    COLOR_STANDARD_BT601_PAL, COLOR_STANDARD_BT709, COLOR_STANDARD_BT2020, COLOR_TRANSFER_HLG,
    COLOR_TRANSFER_LINEAR, COLOR_TRANSFER_SDR_VIDEO, COLOR_TRANSFER_ST2084, DecoderCapWire,
    ENC_BITRATE_MODE_CBR, ENC_BITRATE_MODE_VBR, ENC_CAP_FLAG_CBR, ENC_CAP_FLAG_LOW_LATENCY,
    ENC_CAP_FLAG_VBR, ENC_INPUT_FLAG_FORCE_KEYFRAME, ENC_INPUT_FLAG_HAS_FENCE,
    ENC_INPUT_KIND_AHB_POOL, ENC_INPUT_KIND_LOCAL_FRAME, ENC_INPUT_KIND_MEMFD,
    ENC_OUTPUT_FLAG_CODEC_CONFIG, ENC_OUTPUT_FLAG_EOS, ENC_OUTPUT_FLAG_KEYFRAME, ENC_PARAM_BITRATE,
    ENC_PARAM_FORCE_KEYFRAME, ENC_PARAM_FPS, EncoderCapWire, PIXFMT_ABGR32, PIXFMT_ARGB32,
    PIXFMT_NV12, PIXFMT_P010, PIXFMT_RGBA32, PIXFMT_RGBX32, PIXFMT_XBGR32, PIXFMT_XRGB32,
    VIDEO_CREATE_FLAG_10BIT, VIDEO_CREATE_FLAG_CPU_READABLE, VIDEO_INPUT_FLAG_CONFIG,
    VIDEO_INPUT_FLAG_EOS, VIDEO_INPUT_FLAG_KEYFRAME,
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

    pub const fn to_wire(self) -> DecoderCapWire {
        (
            self.codec.wire_id(),
            self.max_width,
            self.max_height,
            self.wire_flags(),
        )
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

    pub const fn to_wire(&self) -> EncoderCapWire {
        (
            self.codec.wire_id(),
            self.max_width,
            self.max_height,
            self.min_width,
            self.min_height,
            self.width_alignment,
            self.height_alignment,
            self.max_bitrate,
            self.max_fps,
            self.wire_flags(),
        )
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
    pub pool_id: u64,
    pub buf_id: u64,
    pub generation: u64,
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

#[derive(Clone, Copy, Debug)]
pub struct EncCreateParams {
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

#[derive(Clone, Copy, Debug)]
pub struct EncQueueInputParams {
    pub buf_index: u32,
    pub input_kind: u32,
    pub length: u32,
    pub data_offset: u32,
    pub stride_y: u32,
    pub stride_uv: u32,
    pub uv_offset: u32,
    pub pixfmt: u32,
    pub flags: u32,
    pub pts_us: i64,
    pub local_frame_handle: u32,
    pub peer_channel_id: u64,
    pub pool_id: u64,
    pub buf_id: u64,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct EncSetParams {
    pub mask: u32,
    pub bitrate: u32,
    pub force_keyframe: u32,
    pub fps_num: u32,
    pub fps_den: u32,
}

#[cfg(test)]
#[path = "protocol_tests.rs"]
mod tests;
