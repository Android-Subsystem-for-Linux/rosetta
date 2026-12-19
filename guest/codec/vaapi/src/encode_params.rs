//! Platform-independent VA-API hardware encoder parameter translation, coded buffer segment
//! status helpers, and Annex-B VCL NALU detection.

use crate::caps::Codec;

pub(crate) const DEFAULT_BITRATE_BPS: u32 = 4_000_000;
pub(crate) const DEFAULT_FPS_NUM: u32 = 30;
pub(crate) const DEFAULT_FPS_DEN: u32 = 1;
pub(crate) const DEFAULT_GOP_SIZE: u32 = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BitrateMode {
    Vbr,
    Cbr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct H264SeqInput {
    pub picture_width_in_mbs: u16,
    pub picture_height_in_mbs: u16,
    pub frame_mbs_only_flag: bool,
    pub frame_cropping_flag: bool,
    pub crop_left: u32,
    pub crop_right: u32,
    pub crop_top: u32,
    pub crop_bottom: u32,
    pub intra_period: u32,
    pub intra_idr_period: u32,
    pub bits_per_second: u32,
    pub level_idc: u8,
    pub timing_info_present: bool,
    pub num_units_in_tick: u32,
    pub time_scale: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HevcSeqInput {
    pub width: u16,
    pub height: u16,
    pub intra_period: u32,
    pub intra_idr_period: u32,
    pub bits_per_second: u32,
    pub general_level_idc: u8,
    pub timing_info_present: bool,
    pub num_units_in_tick: u32,
    pub time_scale: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EncSessionParams {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub bitrate: u32,
    pub bitrate_mode: BitrateMode,
    pub fps_num: u32,
    pub fps_den: u32,
    pub gop_size: u32,
    pub h264_level_idc: u8,
    pub hevc_level_idc: u8,
    pub prepend_sps_pps: bool,
}

impl EncSessionParams {
    pub(crate) fn for_context(codec: Codec, width: u32, height: u32, is_cbr: bool) -> Self {
        Self {
            codec,
            width: align_even(width.max(16)),
            height: align_even(height.max(16)),
            bitrate: DEFAULT_BITRATE_BPS,
            bitrate_mode: if is_cbr {
                BitrateMode::Cbr
            } else {
                BitrateMode::Vbr
            },
            fps_num: DEFAULT_FPS_NUM,
            fps_den: DEFAULT_FPS_DEN,
            gop_size: DEFAULT_GOP_SIZE,
            h264_level_idc: 0,
            hevc_level_idc: 0,
            prepend_sps_pps: true,
        }
    }

    pub(crate) fn apply_h264_sequence(&mut self, seq: &H264SeqInput) {
        let coded_w = u32::from(seq.picture_width_in_mbs).saturating_mul(16);
        let coded_h = u32::from(seq.picture_height_in_mbs).saturating_mul(16);
        if coded_w >= 16 && coded_h >= 16 {
            let (mut w, mut h) = (coded_w, coded_h);
            if seq.frame_cropping_flag {
                let crop_x = seq
                    .crop_left
                    .saturating_add(seq.crop_right)
                    .saturating_mul(2);
                let unit_y = if seq.frame_mbs_only_flag { 2u32 } else { 4u32 };
                let crop_y = seq
                    .crop_top
                    .saturating_add(seq.crop_bottom)
                    .saturating_mul(unit_y);
                if crop_x < coded_w && crop_y < coded_h {
                    w = coded_w - crop_x;
                    h = coded_h - crop_y;
                }
            }
            self.width = align_even(w.max(16));
            self.height = align_even(h.max(16));
        }
        let gop = if seq.intra_idr_period > 0 {
            seq.intra_idr_period
        } else {
            seq.intra_period
        };
        if gop > 0 {
            self.gop_size = gop;
        }
        if seq.bits_per_second > 0 {
            self.bitrate = seq.bits_per_second;
        }
        if seq.level_idc > 0 {
            self.h264_level_idc = seq.level_idc;
        }
        if seq.timing_info_present && seq.num_units_in_tick > 0 && seq.time_scale > 0 {
            let den = seq.num_units_in_tick.saturating_mul(2);
            if let Some((num, den)) = normalize_fps(seq.time_scale, den) {
                self.fps_num = num;
                self.fps_den = den;
            }
        }
    }

    pub(crate) fn apply_hevc_sequence(&mut self, seq: &HevcSeqInput) {
        let (w, h) = (u32::from(seq.width), u32::from(seq.height));
        if w >= 16 && h >= 16 {
            self.width = align_even(w);
            self.height = align_even(h);
        }
        let gop = if seq.intra_idr_period > 0 {
            seq.intra_idr_period
        } else {
            seq.intra_period
        };
        if gop > 0 {
            self.gop_size = gop;
        }
        if seq.bits_per_second > 0 {
            self.bitrate = seq.bits_per_second;
        }
        if seq.general_level_idc > 0 {
            self.hevc_level_idc = seq.general_level_idc;
        }
        if seq.timing_info_present
            && seq.num_units_in_tick > 0
            && seq.time_scale > 0
            && let Some((num, den)) = normalize_fps(seq.time_scale, seq.num_units_in_tick)
        {
            self.fps_num = num;
            self.fps_den = den;
        }
    }

    pub(crate) fn apply_rate_control(&mut self, bits_per_second: u32, target_percentage: u32) {
        if bits_per_second == 0 {
            return;
        }
        self.bitrate =
            if self.bitrate_mode == BitrateMode::Vbr && (1..=100).contains(&target_percentage) {
                ((u64::from(bits_per_second) * u64::from(target_percentage)) / 100)
                    .clamp(1, u64::from(u32::MAX)) as u32
            } else {
                bits_per_second
            };
    }

    pub(crate) fn apply_va_framerate(&mut self, packed: u32) {
        if let Some((num, den)) = parse_va_framerate(packed) {
            self.fps_num = num;
            self.fps_den = den;
        }
    }

    /// Returns V4L2 `timeperframe` `(numerator, denominator)` = `1 / fps`.
    pub(crate) fn v4l2_timeperframe(&self) -> (u32, u32) {
        (self.fps_den.max(1), self.fps_num.max(1))
    }
}

pub(crate) const fn align_even(v: u32) -> u32 {
    (v + 1) & !1
}

const fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

pub(crate) fn normalize_fps(num: u32, den: u32) -> Option<(u32, u32)> {
    if num == 0 || den == 0 {
        return None;
    }
    let g = gcd(num, den).max(1);
    Some((num / g, den / g))
}

/// Unpacks `VAEncMiscParameterFrameRate::framerate` (`(den << 16) | num`, with `den == 0 => 1`).
pub(crate) fn parse_va_framerate(packed: u32) -> Option<(u32, u32)> {
    let num = packed & 0xffff;
    let raw_den = (packed >> 16) & 0xffff;
    let den = if raw_den == 0 { 1 } else { raw_den };
    normalize_fps(num, den)
}

pub(crate) fn h264_level_idc_to_v4l2(level_idc: u8) -> Option<i32> {
    let idx = match level_idc {
        10 => 0,
        11 => 2,
        12 => 3,
        13 => 4,
        20 => 5,
        21 => 6,
        22 => 7,
        30 => 8,
        31 => 9,
        32 => 10,
        40 => 11,
        41 => 12,
        42 => 13,
        50 => 14,
        51 => 15,
        52 => 16,
        60 => 17,
        61 => 18,
        62 => 19,
        _ => return None,
    };
    Some(idx)
}

pub(crate) fn hevc_level_idc_to_v4l2(general_level_idc: u8) -> Option<i32> {
    let idx = match general_level_idc {
        30 => 0,
        60 => 1,
        63 => 2,
        90 => 3,
        93 => 4,
        120 => 5,
        123 => 6,
        150 => 7,
        153 => 8,
        156 => 9,
        180 => 10,
        183 => 11,
        186 => 12,
        _ => return None,
    };
    Some(idx)
}

/// Counts Annex-B NALUs and reports whether any VCL slice NALU is present in `data`.
pub(crate) fn scan_annexb_nalus(codec: Codec, data: &[u8]) -> (usize, bool) {
    let mut i = 0usize;
    let mut nalu_count = 0usize;
    let mut has_vcl = false;
    while i + 3 < data.len() {
        let sc_len = if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            3
        } else if i + 4 < data.len()
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1
        {
            4
        } else {
            i += 1;
            continue;
        };
        let hdr = data[i + sc_len];
        nalu_count += 1;
        let vcl = match codec {
            Codec::H264 => (1..=5).contains(&(hdr & 0x1f)),
            Codec::Hevc => ((hdr >> 1) & 0x3f) <= 31,
            Codec::Vp8 | Codec::Vp9 | Codec::Av1 => true,
        };
        if vcl {
            has_vcl = true;
        }
        i += sc_len + 1;
    }
    if nalu_count == 0 && !data.is_empty() {
        return (1, true);
    }
    (nalu_count, has_vcl)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CodedSegmentDescriptor {
    pub size: u32,
    pub bit_offset: u32,
    pub single_nalu: bool,
    pub bad_bitstream: bool,
}

impl CodedSegmentDescriptor {
    pub(crate) fn from_bitstream(codec: Codec, data: &[u8]) -> Self {
        let (nalu_count, _) = scan_annexb_nalus(codec, data);
        Self {
            size: u32::try_from(data.len()).unwrap_or(u32::MAX),
            bit_offset: 0,
            single_nalu: nalu_count == 1,
            bad_bitstream: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::c_void, mem, ptr};

    /// Mirrors `VACodedBufferSegment` from `<va/va.h>` on 64-bit targets to verify ABI layout
    /// invariants in host tests (Linux builds statically assert exact equality with `sys`).
    #[repr(C)]
    struct TestCodedBufferSegment {
        size: u32,
        bit_offset: u32,
        status: u32,
        reserved: u32,
        buf: *mut c_void,
        next: *mut c_void,
        va_reserved: [u32; 4],
    }

    #[test]
    fn coded_buffer_segment_layout_and_status_invariants() {
        assert_eq!(mem::offset_of!(TestCodedBufferSegment, size), 0);
        assert_eq!(mem::offset_of!(TestCodedBufferSegment, bit_offset), 4);
        assert_eq!(mem::offset_of!(TestCodedBufferSegment, status), 8);
        assert_eq!(mem::offset_of!(TestCodedBufferSegment, reserved), 12);
        assert_eq!(mem::offset_of!(TestCodedBufferSegment, buf), 16);
        assert_eq!(mem::offset_of!(TestCodedBufferSegment, next), 24);
        assert_eq!(mem::size_of::<TestCodedBufferSegment>(), 48);

        let mut payload = vec![
            0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x00, 0x00, 0x01, 0x65, 0x88,
        ];
        let desc = CodedSegmentDescriptor::from_bitstream(Codec::H264, &payload);
        assert_eq!(desc.size, payload.len() as u32);
        assert_eq!(desc.bit_offset, 0);
        assert!(!desc.single_nalu);
        assert!(!desc.bad_bitstream);

        let seg = TestCodedBufferSegment {
            size: desc.size,
            bit_offset: desc.bit_offset,
            status: 0,
            reserved: 0,
            buf: payload.as_mut_ptr().cast::<c_void>(),
            next: ptr::null_mut(),
            va_reserved: [0; 4],
        };
        assert_eq!(seg.size, 12);
        assert_eq!(seg.bit_offset, 0);
        assert_eq!(seg.status & 0x200, 0);
        assert!(seg.next.is_null());
        assert_eq!(seg.buf, payload.as_mut_ptr().cast::<c_void>());

        let single_idr = [0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84];
        let single = CodedSegmentDescriptor::from_bitstream(Codec::H264, &single_idr);
        assert!(single.single_nalu);
    }

    #[test]
    fn h264_sequence_rate_control_and_framerate_translation() {
        let mut p = EncSessionParams::for_context(Codec::H264, 1920, 1080, false);
        p.apply_h264_sequence(&H264SeqInput {
            picture_width_in_mbs: 120,
            picture_height_in_mbs: 68,
            frame_mbs_only_flag: true,
            frame_cropping_flag: true,
            crop_left: 0,
            crop_right: 0,
            crop_top: 0,
            crop_bottom: 4,
            intra_period: 60,
            intra_idr_period: 120,
            bits_per_second: 8_000_000,
            level_idc: 41,
            timing_info_present: true,
            num_units_in_tick: 1001,
            time_scale: 60_000,
        });
        assert_eq!((p.width, p.height), (1920, 1080));
        assert_eq!(p.gop_size, 120);
        assert_eq!(p.bitrate, 8_000_000);
        assert_eq!(p.h264_level_idc, 41);
        assert_eq!(h264_level_idc_to_v4l2(p.h264_level_idc), Some(12));
        assert_eq!((p.fps_num, p.fps_den), (30_000, 1001));
        assert_eq!(p.v4l2_timeperframe(), (1001, 30_000));

        p.apply_rate_control(10_000_000, 80);
        assert_eq!(p.bitrate, 8_000_000);

        p.apply_va_framerate(60);
        assert_eq!((p.fps_num, p.fps_den), (60, 1));
        assert_eq!(p.v4l2_timeperframe(), (1, 60));

        p.apply_va_framerate((100 << 16) | 750);
        assert_eq!((p.fps_num, p.fps_den), (15, 2));
        assert_eq!(p.v4l2_timeperframe(), (2, 15));
    }

    #[test]
    fn hevc_sequence_cbr_rate_control_and_vcl_scanning() {
        let mut p = EncSessionParams::for_context(Codec::Hevc, 1280, 720, true);
        assert_eq!(p.bitrate_mode, BitrateMode::Cbr);
        p.apply_hevc_sequence(&HevcSeqInput {
            width: 3840,
            height: 2160,
            intra_period: 48,
            intra_idr_period: 0,
            bits_per_second: 16_000_000,
            general_level_idc: 153,
            timing_info_present: true,
            num_units_in_tick: 1,
            time_scale: 60,
        });
        assert_eq!((p.width, p.height), (3840, 2160));
        assert_eq!(p.gop_size, 48);
        assert_eq!(p.bitrate, 16_000_000);
        assert_eq!(hevc_level_idc_to_v4l2(p.hevc_level_idc), Some(8));
        assert_eq!((p.fps_num, p.fps_den), (60, 1));

        p.apply_rate_control(12_000_000, 75);
        assert_eq!(p.bitrate, 12_000_000);

        let h264_cfg = [0, 0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x68, 0xce];
        assert_eq!(scan_annexb_nalus(Codec::H264, &h264_cfg), (2, false));
        let h264_idr = [0, 0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x65, 0x88];
        assert_eq!(scan_annexb_nalus(Codec::H264, &h264_idr), (2, true));

        let hevc_cfg = [
            0,
            0,
            0,
            1,
            32 << 1,
            1,
            0,
            0,
            0,
            1,
            33 << 1,
            1,
            0,
            0,
            0,
            1,
            34 << 1,
            1,
        ];
        assert_eq!(scan_annexb_nalus(Codec::Hevc, &hevc_cfg), (3, false));
        let hevc_idr = [0, 0, 0, 1, 19 << 1, 1, 0xaf];
        assert_eq!(scan_annexb_nalus(Codec::Hevc, &hevc_idr), (1, true));
    }
}
