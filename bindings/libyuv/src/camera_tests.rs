//! Host unit tests for `asl_libyuv` camera conversion: 0/90/180/270 rotation, aspect-preserving
//! center-crop + scale, horizontal mirroring, NV12/YU12/YUYV output, scratch reuse, and Android
//! semi-planar `uv_size - 1` trailing-byte omission.

use crate::{
    CameraConvertConfig, CameraConvertScratch, CropRect, OutputPixelFormat, RotationMode,
    ScaleFilter, YuvPlane, compute_center_crop, convert_android_yuv420_to_output,
};

struct SyntheticNv12 {
    y: Vec<u8>,
    uv: Vec<u8>,
    width: usize,
    height: usize,
    y_stride: usize,
    uv_stride: usize,
}

impl SyntheticNv12 {
    fn from_fn(
        width: usize,
        height: usize,
        y_pad: usize,
        uv_pad: usize,
        y_fn: impl Fn(usize, usize) -> u8,
        u_fn: impl Fn(usize, usize) -> u8,
        v_fn: impl Fn(usize, usize) -> u8,
    ) -> Self {
        let y_stride = width + y_pad;
        let uv_w = width / 2;
        let uv_h = height / 2;
        let uv_stride = uv_w * 2 + uv_pad;
        let mut y = vec![0xee; y_stride * height];
        for r in 0..height {
            for c in 0..width {
                y[r * y_stride + c] = y_fn(r, c);
            }
        }
        let mut uv = vec![0xdd; uv_stride * uv_h];
        for r in 0..uv_h {
            for c in 0..uv_w {
                uv[r * uv_stride + c * 2] = u_fn(r, c);
                uv[r * uv_stride + c * 2 + 1] = v_fn(r, c);
            }
        }
        Self {
            y,
            uv,
            width,
            height,
            y_stride,
            uv_stride,
        }
    }

    /// Returns Android `YUV_420_888` NV12 planes where `u.len` and `v.len` omit the trailing byte
    /// (`len == (uv_h - 1) * uv_row_stride + (uv_w - 1) * 2 + 1`), matching `AImage_getPlaneData`.
    fn android_nv12_planes(&self, omit_trailing_byte: bool) -> (YuvPlane, YuvPlane, YuvPlane) {
        let uv_w = self.width / 2;
        let uv_h = self.height / 2;
        let reported_len = if omit_trailing_byte {
            (uv_h - 1) * self.uv_stride + (uv_w - 1) * 2 + 1
        } else {
            self.uv.len() - 1
        };
        let y = YuvPlane {
            ptr: self.y.as_ptr(),
            len: self.y.len(),
            row_stride: self.y_stride,
            pixel_stride: 1,
        };
        let u = YuvPlane {
            ptr: self.uv.as_ptr(),
            len: reported_len,
            row_stride: self.uv_stride,
            pixel_stride: 2,
        };
        // SAFETY: `self.uv` has length >= 2.
        let v_ptr = unsafe { self.uv.as_ptr().add(1) };
        let v = YuvPlane {
            ptr: v_ptr,
            len: reported_len,
            row_stride: self.uv_stride,
            pixel_stride: 2,
        };
        (y, u, v)
    }
}

fn rotate_coord(
    r: usize,
    c: usize,
    src_w: usize,
    src_h: usize,
    rot: RotationMode,
) -> (usize, usize) {
    match rot {
        RotationMode::Rotate0 => (r, c),
        RotationMode::Rotate90 => (src_h - 1 - c, r),
        RotationMode::Rotate180 => (src_h - 1 - r, src_w - 1 - c),
        RotationMode::Rotate270 => (c, src_w - 1 - r),
    }
}

fn assert_output_matches_expected(
    format: OutputPixelFormat,
    out: &[u8],
    dims: (usize, usize),
    expected: (&[u8], &[u8], &[u8]),
    label: &str,
) {
    let (dst_w, dst_h) = dims;
    let (exp_y, exp_u, exp_v) = expected;
    let dst_uv_w = dst_w / 2;
    match format {
        OutputPixelFormat::Yu12 => {
            assert_eq!(&out[..dst_w * dst_h], exp_y, "YU12 Y {label}");
            assert_eq!(
                &out[dst_w * dst_h..dst_w * dst_h + exp_u.len()],
                exp_u,
                "YU12 U {label}"
            );
            assert_eq!(&out[dst_w * dst_h + exp_u.len()..], exp_v, "YU12 V {label}");
        }
        OutputPixelFormat::Nv12 => {
            assert_eq!(&out[..dst_w * dst_h], exp_y, "NV12 Y {label}");
            for i in 0..exp_u.len() {
                assert_eq!(out[dst_w * dst_h + i * 2], exp_u[i], "NV12 U {label}[{i}]");
                assert_eq!(
                    out[dst_w * dst_h + i * 2 + 1],
                    exp_v[i],
                    "NV12 V {label}[{i}]"
                );
            }
        }
        OutputPixelFormat::Yuyv => {
            for r in 0..dst_h {
                for pair in 0..dst_uv_w {
                    let off = r * dst_w * 2 + pair * 4;
                    assert_eq!(out[off], exp_y[r * dst_w + pair * 2], "YUYV Y0 {label}");
                    assert_eq!(
                        out[off + 1],
                        exp_u[(r / 2) * dst_uv_w + pair],
                        "YUYV U {label}"
                    );
                    assert_eq!(
                        out[off + 2],
                        exp_y[r * dst_w + pair * 2 + 1],
                        "YUYV Y1 {label}"
                    );
                    assert_eq!(
                        out[off + 3],
                        exp_v[(r / 2) * dst_uv_w + pair],
                        "YUYV V {label}"
                    );
                }
            }
        }
    }
}

#[test]
fn rotations_0_90_180_270_match_exact_coordinates_across_yu12_nv12_yuyv() {
    let src_w = 8usize;
    let src_h = 4usize;
    let y_val = |r: usize, c: usize| -> u8 { (0x10 + r * 16 + c) as u8 };
    let u_val = |r: usize, c: usize| -> u8 { (0x80 + r * 16 + c * 3) as u8 };
    let v_val = |r: usize, c: usize| -> u8 { (0xc0 + r * 16 + c * 5) as u8 };
    let frame = SyntheticNv12::from_fn(src_w, src_h, 4, 2, y_val, u_val, v_val);
    let (y_p, u_p, v_p) = frame.android_nv12_planes(true);

    let mut scratch = CameraConvertScratch::new();
    for rot in [
        RotationMode::Rotate0,
        RotationMode::Rotate90,
        RotationMode::Rotate180,
        RotationMode::Rotate270,
    ] {
        let (dst_w, dst_h) = rot.rotated_dims(src_w, src_h);
        let (dst_uv_w, dst_uv_h) = (dst_w / 2, dst_h / 2);

        let mut exp_y = vec![0u8; dst_w * dst_h];
        for r in 0..dst_h {
            for c in 0..dst_w {
                let (sr, sc) = rotate_coord(r, c, src_w, src_h, rot);
                exp_y[r * dst_w + c] = y_val(sr, sc);
            }
        }
        let mut exp_u = vec![0u8; dst_uv_w * dst_uv_h];
        let mut exp_v = vec![0u8; dst_uv_w * dst_uv_h];
        for r in 0..dst_uv_h {
            for c in 0..dst_uv_w {
                let (sr, sc) = rotate_coord(r, c, src_w / 2, src_h / 2, rot);
                exp_u[r * dst_uv_w + c] = u_val(sr, sc);
                exp_v[r * dst_uv_w + c] = v_val(sr, sc);
            }
        }

        for fmt in [
            OutputPixelFormat::Yu12,
            OutputPixelFormat::Nv12,
            OutputPixelFormat::Yuyv,
        ] {
            let expected_layout = fmt.layout(dst_w, dst_h).expect("layout");
            let mut out = vec![0u8; expected_layout.bytes_written];
            let cfg = CameraConvertConfig {
                src_width: src_w,
                src_height: src_h,
                dst_width: dst_w,
                dst_height: dst_h,
                rotation: rot,
                mirror_horizontal: false,
                output_format: fmt,
                filter: ScaleFilter::Bilinear,
            };
            // SAFETY: Synthetic buffers live across the call.
            let lay = unsafe {
                convert_android_yuv420_to_output(y_p, u_p, v_p, cfg, &mut scratch, &mut out)
            }
            .expect("rotate convert");
            assert_eq!(lay, expected_layout);
            assert_output_matches_expected(
                fmt,
                &out,
                (dst_w, dst_h),
                (&exp_y, &exp_u, &exp_v),
                &format!("{rot:?}"),
            );
        }
    }
}

#[test]
fn center_crop_preserves_aspect_and_excludes_outer_wings() {
    assert_eq!(
        compute_center_crop(16, 8, 4, 4),
        CropRect {
            x: 4,
            y: 0,
            width: 8,
            height: 8
        }
    );
    assert_eq!(
        compute_center_crop(8, 16, 4, 4),
        CropRect {
            x: 0,
            y: 4,
            width: 8,
            height: 8
        }
    );
    assert_eq!(
        compute_center_crop(1920, 1080, 640, 480),
        CropRect {
            x: 240,
            y: 0,
            width: 1440,
            height: 1080
        }
    );

    // Wide 16x8 source -> 4x4 square target: center 8x8 has (Y=200, U=90, V=170), wings have (20, 30, 40).
    let wide = SyntheticNv12::from_fn(
        16,
        8,
        0,
        0,
        |_r, c| if (4..12).contains(&c) { 200 } else { 20 },
        |_r, c| if (2..6).contains(&c) { 90 } else { 30 },
        |_r, c| if (2..6).contains(&c) { 170 } else { 40 },
    );
    let (y_p, u_p, v_p) = wide.android_nv12_planes(true);
    let mut scratch = CameraConvertScratch::new();
    let mut out = vec![0u8; 4 * 4 * 3 / 2];
    let cfg = CameraConvertConfig {
        src_width: 16,
        src_height: 8,
        dst_width: 4,
        dst_height: 4,
        rotation: RotationMode::Rotate0,
        mirror_horizontal: false,
        output_format: OutputPixelFormat::Nv12,
        filter: ScaleFilter::Box,
    };
    // SAFETY: Synthetic buffers live across the call.
    unsafe { convert_android_yuv420_to_output(y_p, u_p, v_p, cfg, &mut scratch, &mut out) }
        .expect("center crop + scale");
    assert!(out[..16].iter().all(|&b| b == 200), "Y={:?}", &out[..16]);
    for pair in out[16..].as_chunks::<2>().0 {
        assert_eq!(pair, &[90, 170]);
    }
}

#[test]
fn horizontal_mirror_reverses_columns_for_all_output_formats() {
    let w = 8usize;
    let h = 4usize;
    let y_val = |r: usize, c: usize| -> u8 { (10 + r * 20 + c) as u8 };
    let u_val = |r: usize, c: usize| -> u8 { (100 + r * 10 + c) as u8 };
    let v_val = |r: usize, c: usize| -> u8 { (150 + r * 10 + c) as u8 };
    let frame = SyntheticNv12::from_fn(w, h, 0, 0, y_val, u_val, v_val);
    let (y_p, u_p, v_p) = frame.android_nv12_planes(true);

    let mut scratch = CameraConvertScratch::new();
    for fmt in [
        OutputPixelFormat::Nv12,
        OutputPixelFormat::Yu12,
        OutputPixelFormat::Yuyv,
    ] {
        let layout = fmt.layout(w, h).expect("layout");
        let mut out = vec![0u8; layout.bytes_written];
        let cfg = CameraConvertConfig {
            src_width: w,
            src_height: h,
            dst_width: w,
            dst_height: h,
            rotation: RotationMode::Rotate0,
            mirror_horizontal: true,
            output_format: fmt,
            filter: ScaleFilter::Bilinear,
        };
        // SAFETY: Synthetic buffers live across the call.
        unsafe { convert_android_yuv420_to_output(y_p, u_p, v_p, cfg, &mut scratch, &mut out) }
            .expect("mirror");
        match fmt {
            OutputPixelFormat::Yu12 => {
                for r in 0..h {
                    for c in 0..w {
                        assert_eq!(out[r * w + c], y_val(r, w - 1 - c));
                    }
                }
                let uv_w = w / 2;
                let uv_h = h / 2;
                for r in 0..uv_h {
                    for c in 0..uv_w {
                        assert_eq!(out[w * h + r * uv_w + c], u_val(r, uv_w - 1 - c));
                        assert_eq!(
                            out[w * h + uv_w * uv_h + r * uv_w + c],
                            v_val(r, uv_w - 1 - c)
                        );
                    }
                }
            }
            OutputPixelFormat::Nv12 => {
                for r in 0..h {
                    for c in 0..w {
                        assert_eq!(out[r * w + c], y_val(r, w - 1 - c));
                    }
                }
                let uv_w = w / 2;
                let uv_h = h / 2;
                for r in 0..uv_h {
                    for c in 0..uv_w {
                        let off = w * h + (r * uv_w + c) * 2;
                        assert_eq!(out[off], u_val(r, uv_w - 1 - c));
                        assert_eq!(out[off + 1], v_val(r, uv_w - 1 - c));
                    }
                }
            }
            OutputPixelFormat::Yuyv => {
                let uv_w = w / 2;
                for r in 0..h {
                    for pair in 0..uv_w {
                        let off = r * w * 2 + pair * 4;
                        assert_eq!(out[off], y_val(r, w - 1 - pair * 2));
                        assert_eq!(out[off + 1], u_val(r / 2, uv_w - 1 - pair));
                        assert_eq!(out[off + 2], y_val(r, w - 2 - pair * 2));
                        assert_eq!(out[off + 3], v_val(r / 2, uv_w - 1 - pair));
                    }
                }
            }
        }
    }
}

#[test]
fn android_uv_minus_one_boundary_accepts_exact_and_rejects_short_and_reuses_scratch() {
    let w = 12usize;
    let h = 8usize;
    let frame = SyntheticNv12::from_fn(
        w,
        h,
        0,
        0,
        |r, c| (r * w + c) as u8,
        |r, c| (0x40 + r * 8 + c) as u8,
        |r, c| (0x90 + r * 8 + c) as u8,
    );
    // Exact Android semi-planar `uv_size - 1` length: (4 - 1)*12 + (6 - 1)*2 + 1 = 47 == 48 - 1.
    let (y_p, mut u_p, v_p) = frame.android_nv12_planes(true);
    assert_eq!(u_p.len, (w / 2) * (h / 2) * 2 - 1);
    assert_eq!(v_p.len, (w / 2) * (h / 2) * 2 - 1);

    let cfg = CameraConvertConfig {
        src_width: w,
        src_height: h,
        dst_width: 6,
        dst_height: 8,
        rotation: RotationMode::Rotate90,
        mirror_horizontal: true,
        output_format: OutputPixelFormat::Nv12,
        filter: ScaleFilter::Bilinear,
    };
    let mut scratch = CameraConvertScratch::new();
    let mut out = vec![0u8; 6 * 8 * 3 / 2];

    // Warmup frame allocates scratch once.
    // SAFETY: Synthetic buffers live across the call.
    unsafe { convert_android_yuv420_to_output(y_p, u_p, v_p, cfg, &mut scratch, &mut out) }
        .expect("exact uv_size - 1 must succeed");
    let caps_after_first = scratch.capacities();

    // Second frame reuses scratch without reallocation.
    // SAFETY: Synthetic buffers live across the call.
    unsafe { convert_android_yuv420_to_output(y_p, u_p, v_p, cfg, &mut scratch, &mut out) }
        .expect("second frame must succeed");
    assert_eq!(scratch.capacities(), caps_after_first);

    // One byte shorter (`uv_size - 2`) MUST be rejected.
    u_p.len -= 1;
    // SAFETY: Bounds check rejects before reading past `u_p.len`.
    assert!(
        unsafe { convert_android_yuv420_to_output(y_p, u_p, v_p, cfg, &mut scratch, &mut out) }
            .is_err()
    );
}
