//! Wire protocol shared between Sentry's `/dev/video0` V4L2 M2M driver and the host
//! `DisplayTrade` hardware video decoder (`<socketDir>/video`, `AF_UNIX` + `SOCK_SEQPACKET`).
//!
//! All opcodes, codec IDs, flags, color constants, and wire layouts are single-sourced from
//! `//contracts/abi/video`.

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
    VIDEO_INPUT_FLAG_KEYFRAME, VIDEO_RESP_CAPS, VIDEO_RESP_OK, VideoCodecCapWire, VideoEvtError,
    VideoEvtInputDone, VideoEvtOutputReady, VideoEvtSourceChange, VideoMsgHeader,
    VideoRespCapsHeader, VideoRespOk,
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

pub fn read_u32(buf: &[u8], off: usize) -> Option<u32> {
    let bytes: [u8; 4] = buf.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

pub fn read_i64(buf: &[u8], off: usize) -> Option<i64> {
    let bytes: [u8; 8] = buf.get(off..off + 8)?.try_into().ok()?;
    Some(i64::from_le_bytes(bytes))
}

pub fn encode_resp_ok(seq: u32, status: i32) -> [u8; core::mem::size_of::<VideoRespOk>()] {
    let mut out = [0u8; core::mem::size_of::<VideoRespOk>()];
    out[0..4].copy_from_slice(&VIDEO_RESP_OK.to_le_bytes());
    out[4..8].copy_from_slice(&seq.to_le_bytes());
    out[8..12].copy_from_slice(&status.to_le_bytes());
    out
}

pub fn encode_resp_caps(seq: u32, caps: &[NativeVideoCodecCap]) -> Vec<u8> {
    let hdr_size = core::mem::size_of::<VideoRespCapsHeader>();
    let cap_size = core::mem::size_of::<VideoCodecCapWire>();
    let mut out = Vec::with_capacity(hdr_size + caps.len() * cap_size);
    out.extend_from_slice(&VIDEO_RESP_CAPS.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&(caps.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for cap in caps {
        out.extend_from_slice(&cap.codec.wire_id().to_le_bytes());
        out.extend_from_slice(&cap.max_width.to_le_bytes());
        out.extend_from_slice(&cap.max_height.to_le_bytes());
        out.extend_from_slice(&cap.wire_flags().to_le_bytes());
    }
    out
}

pub fn encode_evt_input_done(
    buf_index: u32,
    status: i32,
) -> [u8; core::mem::size_of::<VideoEvtInputDone>()] {
    let mut out = [0u8; core::mem::size_of::<VideoEvtInputDone>()];
    out[0..4].copy_from_slice(&VIDEO_EVT_INPUT_DONE.to_le_bytes());
    out[8..12].copy_from_slice(&buf_index.to_le_bytes());
    out[12..16].copy_from_slice(&status.to_le_bytes());
    out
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
    let mut out = [0u8; core::mem::size_of::<VideoEvtOutputReady>()];
    out[0..4].copy_from_slice(&VIDEO_EVT_OUTPUT_READY.to_le_bytes());
    out[8..12].copy_from_slice(&p.cap_index.to_le_bytes());
    out[12..16].copy_from_slice(&p.frame_handle.to_le_bytes());
    out[16..20].copy_from_slice(&p.width.to_le_bytes());
    out[20..24].copy_from_slice(&p.height.to_le_bytes());
    out[24..28].copy_from_slice(&p.stride_y.to_le_bytes());
    out[28..32].copy_from_slice(&p.stride_uv.to_le_bytes());
    out[32..36].copy_from_slice(&p.uv_offset.to_le_bytes());
    out[36..40].copy_from_slice(&p.fourcc.to_le_bytes());
    out[40..48].copy_from_slice(&p.pts_us.to_le_bytes());
    out[48..52].copy_from_slice(&p.flags.to_le_bytes());
    out[52..56].copy_from_slice(&p.crop_left.to_le_bytes());
    out[56..60].copy_from_slice(&p.crop_top.to_le_bytes());
    out[60..64].copy_from_slice(&p.crop_width.to_le_bytes());
    out[64..68].copy_from_slice(&p.crop_height.to_le_bytes());
    out[68..72].copy_from_slice(&p.color.standard.to_le_bytes());
    out[72..76].copy_from_slice(&p.color.transfer.to_le_bytes());
    out[76..80].copy_from_slice(&p.color.range.to_le_bytes());
    out[80..84].copy_from_slice(&(u32::from(p.has_fence)).to_le_bytes());
    out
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
    let mut out = [0u8; core::mem::size_of::<VideoEvtSourceChange>()];
    out[0..4].copy_from_slice(&VIDEO_EVT_SOURCE_CHANGE.to_le_bytes());
    out[8..12].copy_from_slice(&p.width.to_le_bytes());
    out[12..16].copy_from_slice(&p.height.to_le_bytes());
    out[16..20].copy_from_slice(&p.crop_left.to_le_bytes());
    out[20..24].copy_from_slice(&p.crop_top.to_le_bytes());
    out[24..28].copy_from_slice(&p.crop_width.to_le_bytes());
    out[28..32].copy_from_slice(&p.crop_height.to_le_bytes());
    out[32..36].copy_from_slice(&p.fourcc.to_le_bytes());
    out[36..40].copy_from_slice(&p.color.standard.to_le_bytes());
    out[40..44].copy_from_slice(&p.color.transfer.to_le_bytes());
    out[44..48].copy_from_slice(&p.color.range.to_le_bytes());
    out[48..52].copy_from_slice(&p.min_capture_bufs.to_le_bytes());
    out
}

pub fn encode_evt_eos() -> [u8; core::mem::size_of::<VideoMsgHeader>()] {
    let mut out = [0u8; core::mem::size_of::<VideoMsgHeader>()];
    out[0..4].copy_from_slice(&VIDEO_EVT_EOS.to_le_bytes());
    out
}

pub fn encode_evt_error(errno: i32) -> [u8; core::mem::size_of::<VideoEvtError>()] {
    let mut out = [0u8; core::mem::size_of::<VideoEvtError>()];
    out[0..4].copy_from_slice(&VIDEO_EVT_ERROR.to_le_bytes());
    out[8..12].copy_from_slice(&errno.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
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
        assert_eq!(read_u32(&encoded, 0), Some(VIDEO_RESP_CAPS));
        assert_eq!(read_u32(&encoded, 4), Some(7));
        assert_eq!(read_u32(&encoded, 8), Some(2));
        assert_eq!(read_u32(&encoded, 16), Some(CODEC_H264));
        assert_eq!(read_u32(&encoded, 28), Some(CODEC_FLAG_LOW_LATENCY));
        assert_eq!(read_u32(&encoded, 32), Some(CODEC_HEVC));
        assert_eq!(read_u32(&encoded, 44), Some(CODEC_FLAG_10BIT_P010));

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
        assert_eq!(read_u32(&out, 0), Some(VIDEO_EVT_OUTPUT_READY));
        assert_eq!(read_u32(&out, 12), Some(0xC000_0001));
        assert_eq!(read_i64(&out, 40), Some(33_333));
        assert_eq!(read_u32(&out, 80), Some(1));
    }
}
