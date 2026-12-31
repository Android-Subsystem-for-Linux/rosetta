//! Pure-Rust encoder format math, V4L2-to-Android profile/level/bitrate-mode mapping, GOP
//! duration calculation, monotonic timestamping, and CSD (SPS/PPS/VPS) prepending.

use asl_media::egl_blitter::{ColorMatrix, CpuRgbaFormat};

use crate::protocol::{
    COLOR_RANGE_LIMITED, COLOR_STANDARD_BT601_NTSC, COLOR_STANDARD_BT601_PAL,
    COLOR_TRANSFER_SDR_VIDEO, ColorMeta, ENC_BITRATE_MODE_CBR, ENC_PARAM_BITRATE,
    ENC_PARAM_FORCE_KEYFRAME, ENC_PARAM_FPS, EncSetParams, NativeVideoCodec, NativeVideoEncoderCap,
    PIXFMT_ABGR32, PIXFMT_ARGB32, PIXFMT_RGBA32, PIXFMT_RGBX32, PIXFMT_XBGR32, PIXFMT_XRGB32,
};

/// Android `MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface`.
pub const COLOR_FORMAT_SURFACE: i32 = 0x7F00_0789;
/// Android `MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_VBR`.
pub const ANDROID_BITRATE_MODE_VBR: i32 = 1;
/// Android `MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR`.
pub const ANDROID_BITRATE_MODE_CBR: i32 = 2;

const MIN_BITRATE: u32 = 64_000;
const DEFAULT_BITRATE: u32 = 4_000_000;
const MIN_OPERATING_RATE: u32 = 30;
const MAX_OPERATING_RATE: u32 = 120;

/// Converts V4L2 GOP length in frames and target FPS into Android's integer `i-frame-interval`
/// (in seconds). `gop_frames <= 1` produces `0` (all-intra / keyframe every frame).
pub fn gop_frames_to_seconds(gop_frames: u32, fps: u32) -> i32 {
    if gop_frames <= 1 {
        return 0;
    }
    let fps = u64::from(fps.max(1));
    let secs = (u64::from(gop_frames) + fps / 2) / fps;
    secs.clamp(1, i32::MAX as u64) as i32
}

/// Computes integer FPS from wire `(fps_num, fps_den)` clamped to `1..=max_fps`.
pub fn compute_fps(fps_num: u32, fps_den: u32, max_fps: u32) -> u32 {
    let cap_fps = max_fps.max(1);
    if fps_num == 0 || fps_den == 0 {
        return 30.min(cap_fps);
    }
    let den = u64::from(fps_den);
    let fps = (u64::from(fps_num) + den / 2) / den;
    fps.clamp(1, u64::from(cap_fps)) as u32
}

/// Validated runtime parameter updates decoded from [`EncSetParams`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedSetParams {
    pub bitrate: Option<i32>,
    pub request_sync: bool,
    pub operating_rate: Option<i32>,
}

/// Validates and maps runtime encoder parameter updates (`ENC_PARAM_*`), returning `-EINVAL` on
/// invalid frame-rate fractions rather than silently dropping `ENC_PARAM_FPS`.
pub fn resolve_set_params(
    req: &EncSetParams,
    cap: &NativeVideoEncoderCap,
) -> Result<ResolvedSetParams, i32> {
    let bitrate = if (req.mask & ENC_PARAM_BITRATE) != 0 && req.bitrate > 0 {
        Some(clamp_bitrate(req.bitrate, cap))
    } else {
        None
    };
    let request_sync = (req.mask & ENC_PARAM_FORCE_KEYFRAME) != 0 && req.force_keyframe != 0;
    let operating_rate = if (req.mask & ENC_PARAM_FPS) != 0 {
        if req.fps_num == 0 || req.fps_den == 0 {
            return Err(-libc::EINVAL);
        }
        let fps = compute_fps(req.fps_num, req.fps_den, cap.max_fps);
        Some(tuned_operating_rate(fps, cap.max_fps))
    } else {
        None
    };
    Ok(ResolvedSetParams {
        bitrate,
        request_sync,
        operating_rate,
    })
}

/// Computes the encoder operating-rate hint clamped to `30..=min(max_fps, 120)`.
pub fn tuned_operating_rate(fps: u32, max_fps: u32) -> i32 {
    let upper = max_fps.clamp(MIN_OPERATING_RATE, MAX_OPERATING_RATE);
    fps.clamp(MIN_OPERATING_RATE, upper) as i32
}

/// Clamps and aligns `(width, height)` against discovered encoder hardware capabilities.
pub fn align_clamp_dims(width: u32, height: u32, cap: &NativeVideoEncoderCap) -> (u32, u32) {
    let align_w = cap.width_alignment.max(2);
    let align_h = cap.height_alignment.max(2);
    let min_w = align_up(cap.min_width.max(16), align_w);
    let min_h = align_up(cap.min_height.max(16), align_h);
    let max_w = align_down(cap.max_width.max(min_w), align_w).max(min_w);
    let max_h = align_down(cap.max_height.max(min_h), align_h).max(min_h);
    let w = align_up(width.clamp(min_w, max_w), align_w).clamp(min_w, max_w);
    let h = align_up(height.clamp(min_h, max_h), align_h).clamp(min_h, max_h);
    (w, h)
}

/// Clamps requested bitrate against `[64 kbps, cap.max_bitrate]`.
pub fn clamp_bitrate(requested: u32, cap: &NativeVideoEncoderCap) -> i32 {
    let max_br = cap.max_bitrate.max(MIN_BITRATE).min(i32::MAX as u32);
    let target = if requested == 0 {
        DEFAULT_BITRATE
    } else {
        requested
    };
    target.clamp(MIN_BITRATE, max_br) as i32
}

/// Maps wire `ENC_BITRATE_MODE_*` to Android `MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_*`.
pub fn map_bitrate_mode(wire_mode: u32, cap: &NativeVideoEncoderCap) -> i32 {
    if wire_mode == ENC_BITRATE_MODE_CBR {
        if cap.cbr_supported {
            ANDROID_BITRATE_MODE_CBR
        } else {
            ANDROID_BITRATE_MODE_VBR
        }
    } else if cap.vbr_supported || !cap.cbr_supported {
        ANDROID_BITRATE_MODE_VBR
    } else {
        ANDROID_BITRATE_MODE_CBR
    }
}

/// Maps Sentry's V4L2 H.264/HEVC profile & level menu indices to Android
/// `MediaCodecInfo.CodecProfileLevel` constants.
pub fn map_profile_level(codec: NativeVideoCodec, profile: u32, level: u32) -> Option<(i32, i32)> {
    match codec {
        NativeVideoCodec::H264 => {
            let p = match profile {
                0 => 0x01,    // AVCProfileBaseline
                1 => 0x10000, // AVCProfileConstrainedBaseline
                2 => 0x02,    // AVCProfileMain
                4 => 0x08,    // AVCProfileHigh
                _ => return None,
            };
            let l = match level {
                0 => 0x01,     // AVCLevel1
                1 => 0x02,     // AVCLevel1b
                2 => 0x04,     // AVCLevel11
                3 => 0x08,     // AVCLevel12
                4 => 0x10,     // AVCLevel13
                5 => 0x20,     // AVCLevel2
                6 => 0x40,     // AVCLevel21
                7 => 0x80,     // AVCLevel22
                8 => 0x100,    // AVCLevel3
                9 => 0x200,    // AVCLevel31
                10 => 0x400,   // AVCLevel32
                11 => 0x800,   // AVCLevel4
                12 => 0x1000,  // AVCLevel41
                13 => 0x2000,  // AVCLevel42
                14 => 0x4000,  // AVCLevel5
                15 => 0x8000,  // AVCLevel51
                16 => 0x10000, // AVCLevel52
                _ => return None,
            };
            Some((p, l))
        }
        NativeVideoCodec::Hevc => {
            let p = match profile {
                0 => 0x01, // HEVCProfileMain
                _ => return None,
            };
            let l = match level {
                0 => 0x01,    // HEVCMainTierLevel1
                1 => 0x04,    // HEVCMainTierLevel2
                2 => 0x10,    // HEVCMainTierLevel21
                3 => 0x40,    // HEVCMainTierLevel3
                4 => 0x100,   // HEVCMainTierLevel31
                5 => 0x400,   // HEVCMainTierLevel4
                6 => 0x1000,  // HEVCMainTierLevel41
                7 => 0x4000,  // HEVCMainTierLevel5
                8 => 0x10000, // HEVCMainTierLevel51
                9 => 0x40000, // HEVCMainTierLevel52
                _ => return None,
            };
            Some((p, l))
        }
        _ => None,
    }
}

/// Computes strictly monotonic presentation timestamps in nanoseconds for `eglPresentationTimeANDROID`.
pub fn compute_monotonic_pts_ns(pts_us: i64, last_pts_ns: &mut Option<i64>) -> i64 {
    let raw_ns = pts_us.max(0).saturating_mul(1_000);
    let next = match *last_pts_ns {
        Some(prev) => raw_ns.max(prev.saturating_add(1_000)),
        None => raw_ns,
    };
    *last_pts_ns = Some(next);
    next
}

/// Copies an encoded access unit into `dst`, prepending `cached_csd` (SPS/PPS/VPS) on keyframes
/// when `prepend_sps_pps` is enabled and `payload` does not already begin with `cached_csd`.
/// Returns `Ok(written)` or `Err(required_bytes)` when `dst` is too small.
pub fn compose_encoder_output(
    cached_csd: &[u8],
    payload: &[u8],
    is_keyframe: bool,
    prepend_sps_pps: bool,
    dst: &mut [u8],
) -> Result<usize, usize> {
    let need_prepend = is_keyframe
        && prepend_sps_pps
        && !cached_csd.is_empty()
        && !payload.starts_with(cached_csd);
    let csd_len = if need_prepend { cached_csd.len() } else { 0 };
    let required = csd_len.checked_add(payload.len()).ok_or(usize::MAX)?;
    if required > dst.len() {
        return Err(required);
    }
    if need_prepend {
        dst[..csd_len].copy_from_slice(cached_csd);
    }
    dst[csd_len..required].copy_from_slice(payload);
    Ok(required)
}

/// Maps wire 32bpp pixel format constants to `EglBlitter`'s [`CpuRgbaFormat`].
pub fn map_cpu_rgba_format(pixfmt: u32) -> Option<CpuRgbaFormat> {
    match pixfmt {
        PIXFMT_ABGR32 => Some(CpuRgbaFormat::Abgr32),
        PIXFMT_XBGR32 => Some(CpuRgbaFormat::Xbgr32),
        PIXFMT_ARGB32 => Some(CpuRgbaFormat::Argb32),
        PIXFMT_XRGB32 => Some(CpuRgbaFormat::Xrgb32),
        PIXFMT_RGBA32 => Some(CpuRgbaFormat::Rgba32),
        PIXFMT_RGBX32 => Some(CpuRgbaFormat::Rgbx32),
        _ => None,
    }
}

/// Resolves the NV12 YUV-to-RGB shader color matrix from encoder creation color metadata.
pub fn color_matrix_for_encoder(
    color_standard: u32,
    color_range: u32,
    width: u32,
    height: u32,
) -> ColorMatrix {
    ColorMeta {
        standard: color_standard,
        transfer: 0,
        range: color_range,
    }
    .to_color_matrix(width, height)
}

/// Returns the truthful BT.601 Limited output colorimetry for `COLOR_FormatSurface`
/// (`RGBA_8888` -> hardware YUV) encoders.
///
/// Qualcomm's `QC2C2DEngine` (as also seen in Android's built-in `screenrecord`) converts
/// `RGBA8888` input surfaces to `VENUS_NV12` using BT.601 Limited regardless of requested BT.709
/// VUI. Configuring both `AMediaFormat` VUI and `ANativeWindow` dataspace to BT.601 Limited keeps
/// encoded pixels and SPS VUI strictly aligned across Qualcomm and dataspace-honoring SoCs while
/// `EglBlitter` still decodes caller NV12 inputs with their true BT.709/BT.601 matrix.
pub fn surface_output_color(req_standard: u32) -> ColorMeta {
    let standard = if req_standard == COLOR_STANDARD_BT601_PAL {
        COLOR_STANDARD_BT601_PAL
    } else {
        COLOR_STANDARD_BT601_NTSC
    };
    ColorMeta {
        standard,
        transfer: COLOR_TRANSFER_SDR_VIDEO,
        range: COLOR_RANGE_LIMITED,
    }
}

/// Resolves the effective pixel crop rectangle `[left, top, right, bottom]` when blitting a local
/// decoded AHB frame (`buf_w x buf_h`) into an encoder surface (`dst_w x dst_h`).
///
/// When a decoder emits an uncropped macroblock/CTU-padded buffer (e.g. `1920x1088` from VA-API
/// H.264 decode) and the encoder targets unpadded display dimensions (`1920x1080`, within 64 px),
/// crops top-left `[0, 0, dst_w, dst_h]` 1:1 instead of scaling the bottom padding band.
pub fn resolve_local_frame_crop(
    crop: [i32; 4],
    buf_w: u32,
    buf_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> [i32; 4] {
    let is_full_uncropped =
        crop[0] <= 0 && crop[1] <= 0 && crop[2] == buf_w as i32 && crop[3] == buf_h as i32;
    let is_coded_pad = is_full_uncropped
        && dst_w > 0
        && dst_h > 0
        && dst_w <= buf_w
        && dst_h <= buf_h
        && (buf_w - dst_w) <= 64
        && (buf_h - dst_h) <= 64;
    if is_coded_pad {
        [0, 0, dst_w as i32, dst_h as i32]
    } else {
        crop
    }
}

/// Validates `(data_offset, length)` against a mapped CPU frame buffer of `buf_len` bytes and
/// returns the exact payload range `data_offset..end`.
///
/// `length == 0` spans `data_offset..buf_len` (preserving V4L2 `bytesused == 0` whole-buffer
/// semantics) while rejecting `data_offset >= buf_len` or `data_offset + length > buf_len`.
pub fn resolve_cpu_slice_range(
    buf_len: usize,
    data_offset: u32,
    length: u32,
) -> Result<std::ops::Range<usize>, i32> {
    let off = data_offset as usize;
    if length == 0 {
        if off >= buf_len {
            return Err(-libc::EINVAL);
        }
        return Ok(off..buf_len);
    }
    let end = off.checked_add(length as usize).ok_or(-libc::EINVAL)?;
    if end > buf_len {
        return Err(-libc::EINVAL);
    }
    Ok(off..end)
}

fn align_up(v: u32, align: u32) -> u32 {
    let a = align.max(1);
    let rem = v % a;
    if rem == 0 {
        v
    } else {
        v.saturating_add(a - rem)
    }
}

fn align_down(v: u32, align: u32) -> u32 {
    let a = align.max(1);
    v - (v % a)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_cap() -> NativeVideoEncoderCap {
        NativeVideoEncoderCap {
            codec: NativeVideoCodec::H264,
            codec_name: "c2.qti.avc.encoder".to_owned(),
            min_width: 176,
            max_width: 3840,
            min_height: 144,
            max_height: 2160,
            width_alignment: 16,
            height_alignment: 16,
            max_bitrate: 20_000_000,
            max_fps: 60,
            cbr_supported: true,
            vbr_supported: true,
            low_latency: false,
        }
    }

    #[test]
    fn gop_frames_to_seconds_handles_all_intra_and_rounding() {
        assert_eq!(gop_frames_to_seconds(0, 30), 0);
        assert_eq!(gop_frames_to_seconds(1, 30), 0);
        assert_eq!(gop_frames_to_seconds(2, 60), 1);
        assert_eq!(gop_frames_to_seconds(30, 30), 1);
        assert_eq!(gop_frames_to_seconds(45, 30), 2);
        assert_eq!(gop_frames_to_seconds(60, 30), 2);
        assert_eq!(gop_frames_to_seconds(120, 0), 120);
    }

    #[test]
    fn align_clamp_dims_respects_hardware_alignment_and_bounds() {
        let cap = sample_cap();
        assert_eq!(align_clamp_dims(1919, 1079, &cap), (1920, 1088));
        assert_eq!(align_clamp_dims(64, 64, &cap), (176, 144));
        assert_eq!(align_clamp_dims(8000, 4000, &cap), (3840, 2160));
    }

    #[test]
    fn compose_encoder_output_prepends_csd_only_when_missing_on_keyframes() {
        let csd = [0, 0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x68, 0xce];
        let idr = [0, 0, 0, 1, 0x65, 0x88, 0x99];
        let pframe = [0, 0, 0, 1, 0x41, 0xaa];
        let mut dst = [0u8; 64];

        // Keyframe without CSD -> prepend.
        let n = compose_encoder_output(&csd, &idr, true, true, &mut dst).expect("fits");
        assert_eq!(n, csd.len() + idr.len());
        assert_eq!(&dst[..csd.len()], &csd);
        assert_eq!(&dst[csd.len()..n], &idr);

        // Keyframe already starting with CSD -> do not duplicate.
        let mut already = Vec::from(csd);
        already.extend_from_slice(&idr);
        let n2 = compose_encoder_output(&csd, &already, true, true, &mut dst).expect("fits");
        assert_eq!(n2, already.len());
        assert_eq!(&dst[..n2], &already[..]);

        // P-frame -> never prepend.
        let n3 = compose_encoder_output(&csd, &pframe, false, true, &mut dst).expect("fits");
        assert_eq!(n3, pframe.len());
        assert_eq!(&dst[..n3], &pframe);

        // Keyframe with prepend disabled -> do not prepend.
        let n4 = compose_encoder_output(&csd, &idr, true, false, &mut dst).expect("fits");
        assert_eq!(n4, idr.len());
        assert_eq!(&dst[..n4], &idr);

        // Undersized destination reports exact required byte count instead of truncating.
        let mut tiny = [0u8; 10];
        assert_eq!(
            compose_encoder_output(&csd, &idr, true, true, &mut tiny),
            Err(csd.len() + idr.len())
        );
    }

    #[test]
    fn monotonic_pts_never_regresses() {
        let mut last = None;
        assert_eq!(compute_monotonic_pts_ns(0, &mut last), 0);
        assert_eq!(compute_monotonic_pts_ns(0, &mut last), 1_000);
        assert_eq!(compute_monotonic_pts_ns(33_333, &mut last), 33_333_000);
        assert_eq!(compute_monotonic_pts_ns(10_000, &mut last), 33_334_000);
    }

    #[test]
    fn maps_bitrate_modes_and_profiles() {
        let cap = sample_cap();
        assert_eq!(map_bitrate_mode(0, &cap), ANDROID_BITRATE_MODE_VBR);
        assert_eq!(map_bitrate_mode(1, &cap), ANDROID_BITRATE_MODE_CBR);
        assert_eq!(
            map_profile_level(NativeVideoCodec::H264, 4, 12),
            Some((0x08, 0x1000))
        );
        assert_eq!(
            map_profile_level(NativeVideoCodec::Hevc, 0, 6),
            Some((0x01, 0x1000))
        );
        assert_eq!(map_profile_level(NativeVideoCodec::Av1, 0, 0), None);
    }

    #[test]
    fn maps_all_supported_32bpp_rgba_formats() {
        assert_eq!(
            map_cpu_rgba_format(PIXFMT_ABGR32),
            Some(CpuRgbaFormat::Abgr32)
        );
        assert_eq!(
            map_cpu_rgba_format(PIXFMT_XBGR32),
            Some(CpuRgbaFormat::Xbgr32)
        );
        assert_eq!(
            map_cpu_rgba_format(PIXFMT_ARGB32),
            Some(CpuRgbaFormat::Argb32)
        );
        assert_eq!(
            map_cpu_rgba_format(PIXFMT_XRGB32),
            Some(CpuRgbaFormat::Xrgb32)
        );
        assert_eq!(
            map_cpu_rgba_format(PIXFMT_RGBA32),
            Some(CpuRgbaFormat::Rgba32)
        );
        assert_eq!(
            map_cpu_rgba_format(PIXFMT_RGBX32),
            Some(CpuRgbaFormat::Rgbx32)
        );
        assert_eq!(map_cpu_rgba_format(0), None);
        assert_eq!(map_cpu_rgba_format(99), None);
    }

    #[test]
    fn resolve_set_params_handles_fps_and_rejects_zero_fraction() {
        let cap = sample_cap();
        let req = EncSetParams {
            mask: ENC_PARAM_BITRATE | ENC_PARAM_FORCE_KEYFRAME | ENC_PARAM_FPS,
            bitrate: 5_000_000,
            force_keyframe: 1,
            fps_num: 60_000,
            fps_den: 1_000,
        };
        assert_eq!(
            resolve_set_params(&req, &cap),
            Ok(ResolvedSetParams {
                bitrate: Some(5_000_000),
                request_sync: true,
                operating_rate: Some(60),
            })
        );

        let bad_num = EncSetParams {
            mask: ENC_PARAM_FPS,
            bitrate: 0,
            force_keyframe: 0,
            fps_num: 0,
            fps_den: 1,
        };
        assert_eq!(resolve_set_params(&bad_num, &cap), Err(-libc::EINVAL));

        let bad_den = EncSetParams {
            mask: ENC_PARAM_FPS,
            bitrate: 0,
            force_keyframe: 0,
            fps_num: 30,
            fps_den: 0,
        };
        assert_eq!(resolve_set_params(&bad_den, &cap), Err(-libc::EINVAL));

        let fps_only = EncSetParams {
            mask: ENC_PARAM_FPS,
            bitrate: 0,
            force_keyframe: 0,
            fps_num: 24,
            fps_den: 1,
        };
        assert_eq!(
            resolve_set_params(&fps_only, &cap),
            Ok(ResolvedSetParams {
                bitrate: None,
                request_sync: false,
                operating_rate: Some(30),
            })
        );
    }

    #[test]
    fn surface_output_color_always_aligns_to_bt601_limited() {
        let hd = surface_output_color(crate::protocol::COLOR_STANDARD_BT709);
        assert_eq!(
            hd,
            ColorMeta {
                standard: COLOR_STANDARD_BT601_NTSC,
                transfer: COLOR_TRANSFER_SDR_VIDEO,
                range: COLOR_RANGE_LIMITED,
            }
        );
        assert_eq!(hd.to_android_dataspace(1920, 1080), 0x10c4_0000);

        let pal = surface_output_color(COLOR_STANDARD_BT601_PAL);
        assert_eq!(pal.standard, COLOR_STANDARD_BT601_PAL);
        assert_eq!(pal.to_android_dataspace(720, 576), 0x10c2_0000);
    }

    #[test]
    fn resolve_local_frame_crop_strips_coded_pad_only() {
        assert_eq!(
            resolve_local_frame_crop([0, 0, 1920, 1088], 1920, 1088, 1920, 1080),
            [0, 0, 1920, 1080]
        );
        assert_eq!(
            resolve_local_frame_crop([0, 0, 1920, 1080], 1920, 1088, 1920, 1080),
            [0, 0, 1920, 1080]
        );
        assert_eq!(
            resolve_local_frame_crop([0, 0, 1920, 1088], 1920, 1088, 1280, 720),
            [0, 0, 1920, 1088]
        );
    }

    #[test]
    fn resolve_cpu_slice_range_validates_offset_length_and_bounds() {
        assert_eq!(resolve_cpu_slice_range(65536, 0, 64512), Ok(0..64512));
        assert_eq!(resolve_cpu_slice_range(65536, 64, 64512), Ok(64..64576));
        assert_eq!(resolve_cpu_slice_range(65536, 1024, 64512), Ok(1024..65536));
        assert_eq!(resolve_cpu_slice_range(65536, 0, 0), Ok(0..65536));
        assert_eq!(
            resolve_cpu_slice_range(65536, 1024, 64513),
            Err(-libc::EINVAL)
        );
        assert_eq!(resolve_cpu_slice_range(65536, 65536, 0), Err(-libc::EINVAL));
        assert_eq!(
            resolve_cpu_slice_range(65536, u32::MAX, 1),
            Err(-libc::EINVAL)
        );
    }
}
