//! Wire protocol shared between Sentry's `/dev/video0` V4L2 M2M driver and the host
//! `DisplayTrade` hardware video decoder (`<socketDir>/video`, `AF_UNIX` + `SOCK_SEQPACKET`).
//!
//! All opcodes, codec IDs, flags, color constants, and wire layouts are single-sourced from
//! `//contracts/abi/video`.

use zerocopy::IntoBytes;

pub use asl_abi_video::{
    CODEC_AV1, CODEC_FLAG_10BIT_P010, CODEC_FLAG_LOW_LATENCY, CODEC_H264, CODEC_HEVC, CODEC_VP8,
    CODEC_VP9, COLOR_RANGE_FULL, COLOR_RANGE_LIMITED, COLOR_STANDARD_BT601_NTSC,
    COLOR_STANDARD_BT601_PAL, COLOR_STANDARD_BT709, COLOR_STANDARD_BT2020, COLOR_TRANSFER_HLG,
    COLOR_TRANSFER_LINEAR, COLOR_TRANSFER_SDR_VIDEO, COLOR_TRANSFER_ST2084, PIXFMT_NV12,
    PIXFMT_P010, VIDEO_CMD_CREATE, VIDEO_CMD_DESTROY, VIDEO_CMD_DRAIN, VIDEO_CMD_FLUSH,
    VIDEO_CMD_QUERY_CAPS, VIDEO_CMD_QUEUE_CAPTURE, VIDEO_CMD_QUEUE_INPUT, VIDEO_CMD_READ_FRAME,
    VIDEO_CMD_RELEASE_CAPTURE, VIDEO_CREATE_FLAG_10BIT, VIDEO_CREATE_FLAG_CPU_READABLE,
    VIDEO_EVT_EOS, VIDEO_EVT_ERROR, VIDEO_EVT_INPUT_DONE, VIDEO_EVT_OUTPUT_READY,
    VIDEO_EVT_SOURCE_CHANGE, VIDEO_INPUT_FLAG_CONFIG, VIDEO_INPUT_FLAG_EOS,
    VIDEO_INPUT_FLAG_KEYFRAME, VIDEO_RESP_CAPS, VIDEO_RESP_OK, VideoCodecCapWire, VideoCreateReq,
    VideoEvtError, VideoEvtInputDone, VideoEvtOutputReady, VideoEvtSourceChange, VideoMsgHeader,
    VideoQueueInputReq, VideoRespCapsHeader, VideoRespOk, VideoSlotReq,
};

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
#[cfg_attr(
    all(target_os = "android", feature = "android-display"),
    derive(uniffi::Enum)
)]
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
#[cfg_attr(
    all(target_os = "android", feature = "android-display"),
    derive(uniffi::Record)
)]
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ColorMeta {
    pub standard: u32,
    pub transfer: u32,
    pub range: u32,
}

impl ColorMeta {
    /// Converts Android `MediaFormat` `KEY_COLOR_*` triples into an Android `ADataSpace`
    /// bitmask for `ASurfaceTransaction_setBufferDataSpace`.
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

#[cfg(test)]
mod tests {
    use zerocopy::FromBytes;

    use super::*;

    #[test]
    fn maps_color_meta_to_android_dataspace() {
        let bt709_limited = ColorMeta {
            standard: COLOR_STANDARD_BT709,
            transfer: COLOR_TRANSFER_SDR_VIDEO,
            range: COLOR_RANGE_LIMITED,
        };
        assert_eq!(
            bt709_limited.to_android_dataspace(1920, 1080),
            STANDARD_BT709 | TRANSFER_SMPTE_170M | RANGE_LIMITED
        );
        let bt2020_pq = ColorMeta {
            standard: COLOR_STANDARD_BT2020,
            transfer: COLOR_TRANSFER_ST2084,
            range: COLOR_RANGE_LIMITED,
        };
        assert_eq!(
            bt2020_pq.to_android_dataspace(3840, 2160),
            STANDARD_BT2020 | TRANSFER_ST2084 | RANGE_LIMITED
        );
        // Unspecified metadata defaults to BT.709 for HD and BT.601 for SD.
        assert_eq!(
            ColorMeta::default().to_android_dataspace(1920, 1080),
            STANDARD_BT709 | TRANSFER_SMPTE_170M | RANGE_LIMITED
        );
        assert_eq!(
            ColorMeta::default().to_android_dataspace(640, 480),
            STANDARD_BT601_525 | TRANSFER_SMPTE_170M | RANGE_LIMITED
        );
    }

    #[test]
    fn encodes_caps_and_output_ready_layout() {
        let caps = [
            NativeVideoCodecCap {
                codec: NativeVideoCodec::H264,
                max_width: 3840,
                max_height: 2160,
                ten_bit_p010: false,
                low_latency: true,
            },
            NativeVideoCodecCap {
                codec: NativeVideoCodec::Hevc,
                max_width: 3840,
                max_height: 2160,
                ten_bit_p010: true,
                low_latency: false,
            },
        ];
        let encoded = encode_resp_caps(7, &caps);
        assert_eq!(encoded.len(), 16 + 32);
        let (hdr, rest) = VideoRespCapsHeader::read_from_prefix(&encoded).unwrap();
        assert_eq!((hdr.opcode, hdr.seq, hdr.count), (VIDEO_RESP_CAPS, 7, 2));
        let (cap0, rest) = VideoCodecCapWire::read_from_prefix(rest).unwrap();
        let (cap1, _) = VideoCodecCapWire::read_from_prefix(rest).unwrap();
        assert_eq!(
            (cap0.codec_id, cap0.flags),
            (CODEC_H264, CODEC_FLAG_LOW_LATENCY)
        );
        assert_eq!(
            (cap1.codec_id, cap1.flags),
            (CODEC_HEVC, CODEC_FLAG_10BIT_P010)
        );

        let out = encode_evt_output_ready(&OutputReadyPayload {
            cap_index: 3,
            frame_handle: 0xC000_0001,
            width: 1920,
            height: 1080,
            stride_y: 1920,
            stride_uv: 1920,
            uv_offset: 1920 * 1080,
            fourcc: 0x3231_564e,
            pts_us: 33_333,
            flags: 0,
            crop_left: 0,
            crop_top: 0,
            crop_width: 1920,
            crop_height: 1080,
            color: ColorMeta {
                standard: COLOR_STANDARD_BT709,
                transfer: COLOR_TRANSFER_SDR_VIDEO,
                range: COLOR_RANGE_LIMITED,
            },
            has_fence: true,
        });
        assert_eq!(out.len(), 88);
        let (wire, _) = VideoEvtOutputReady::read_from_prefix(&out).unwrap();
        assert_eq!(wire.opcode, VIDEO_EVT_OUTPUT_READY);
        assert_eq!(wire.frame_handle, 0xC000_0001);
        assert_eq!(wire.pts_us, 33_333);
        assert_eq!(wire.has_fence, 1);
    }
}
