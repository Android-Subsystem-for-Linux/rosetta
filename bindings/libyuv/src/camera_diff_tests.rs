//! Exhaustive pixel-exact differential tests verifying the fused camera conversion pipeline
//! matches an unfused 5-pass reference across all input layouts, rotations, mirrors, crops,
//! scales, and output formats, plus verifying zero scratch allocation on direct 1-pass paths.

use crate::{
    CameraConvertConfig, CameraConvertScratch, CropRect, I420Planes, I420PlanesMut,
    OutputPixelFormat, RotationMode, ScaleFilter, YuvPlane, android420_to_i420,
    compute_center_crop, convert_android_yuv420_to_output, i420_copy, i420_mirror, i420_rotate,
    i420_scale, i420_to_nv12, i420_to_yuy2,
};

struct OwnedI420 {
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
    w: usize,
    h: usize,
}

impl OwnedI420 {
    fn new(w: usize, h: usize) -> Self {
        let uv_len = w.div_ceil(2) * h.div_ceil(2);
        Self {
            y: vec![0; w * h],
            u: vec![0; uv_len],
            v: vec![0; uv_len],
            w,
            h,
        }
    }

    fn as_mut(&mut self) -> I420PlanesMut<'_> {
        let uv_w = self.w.div_ceil(2);
        I420PlanesMut {
            y: &mut self.y,
            stride_y: self.w,
            u: &mut self.u,
            stride_u: uv_w,
            v: &mut self.v,
            stride_v: uv_w,
            width: self.w,
            height: self.h,
        }
    }

    fn view(&self, crop: CropRect) -> I420Planes<'_> {
        let uv_w = self.w.div_ceil(2);
        let y_off = crop.y * self.w + crop.x;
        let uv_off = (crop.y / 2) * uv_w + (crop.x / 2);
        I420Planes {
            y: &self.y[y_off..],
            stride_y: self.w,
            u: &self.u[uv_off..],
            stride_u: uv_w,
            v: &self.v[uv_off..],
            stride_v: uv_w,
            width: crop.width,
            height: crop.height,
        }
    }
}

struct InputFixture {
    src_w: usize,
    src_h: usize,
    y_stride: usize,
    u_stride: usize,
    v_stride: usize,
    uv_stride: usize,
    pad_stride: usize,
    y_buf: Vec<u8>,
    u_i420: Vec<u8>,
    v_i420: Vec<u8>,
    nv12_uv: Vec<u8>,
    nv21_vu: Vec<u8>,
    u_pad: Vec<u8>,
    v_pad: Vec<u8>,
}

impl InputFixture {
    fn new(src_w: usize, src_h: usize) -> Self {
        let y_stride = src_w + 6;
        let uv_w = src_w / 2;
        let uv_h = src_h / 2;
        let mut y_buf = vec![0xeeu8; y_stride * src_h];
        for r in 0..src_h {
            for c in 0..src_w {
                y_buf[r * y_stride + c] = ((r * 29 + c * 7 + 13) & 0xff) as u8;
            }
        }
        let (u_stride, v_stride) = (uv_w + 4, uv_w + 8);
        let mut u_i420 = vec![0xabu8; u_stride * uv_h];
        let mut v_i420 = vec![0xcdu8; v_stride * uv_h];
        let uv_stride = uv_w * 2 + 4;
        let mut nv12_uv = vec![0xddu8; uv_stride * uv_h];
        let mut nv21_vu = vec![0xddu8; uv_stride * uv_h];
        let pad_stride = uv_w * 3 + 5;
        let mut u_pad = vec![0x55u8; pad_stride * uv_h];
        let mut v_pad = vec![0x66u8; pad_stride * uv_h];
        for r in 0..uv_h {
            for c in 0..uv_w {
                let u_val = ((0x30 + r * 19 + c * 5) & 0xff) as u8;
                let v_val = ((0x90 + r * 23 + c * 11) & 0xff) as u8;
                u_i420[r * u_stride + c] = u_val;
                v_i420[r * v_stride + c] = v_val;
                nv12_uv[r * uv_stride + c * 2] = u_val;
                nv12_uv[r * uv_stride + c * 2 + 1] = v_val;
                nv21_vu[r * uv_stride + c * 2] = v_val;
                nv21_vu[r * uv_stride + c * 2 + 1] = u_val;
                u_pad[r * pad_stride + c * 3] = u_val;
                v_pad[r * pad_stride + c * 3] = v_val;
            }
        }
        Self {
            src_w,
            src_h,
            y_stride,
            u_stride,
            v_stride,
            uv_stride,
            pad_stride,
            y_buf,
            u_i420,
            v_i420,
            nv12_uv,
            nv21_vu,
            u_pad,
            v_pad,
        }
    }

    fn y_plane(&self) -> YuvPlane {
        YuvPlane {
            ptr: self.y_buf.as_ptr(),
            len: self.y_buf.len(),
            row_stride: self.y_stride,
            pixel_stride: 1,
        }
    }

    fn chroma_variants(&self) -> [(&'static str, YuvPlane, YuvPlane); 4] {
        let uv_w = self.src_w / 2;
        let uv_h = self.src_h / 2;
        let semi_len = (uv_h - 1) * self.uv_stride + (uv_w - 1) * 2 + 1;
        // SAFETY: `nv12_uv` and `nv21_vu` have length >= 2.
        let (nv12_v_ptr, nv21_u_ptr) =
            unsafe { (self.nv12_uv.as_ptr().add(1), self.nv21_vu.as_ptr().add(1)) };
        [
            (
                "I420",
                YuvPlane {
                    ptr: self.u_i420.as_ptr(),
                    len: self.u_i420.len(),
                    row_stride: self.u_stride,
                    pixel_stride: 1,
                },
                YuvPlane {
                    ptr: self.v_i420.as_ptr(),
                    len: self.v_i420.len(),
                    row_stride: self.v_stride,
                    pixel_stride: 1,
                },
            ),
            (
                "NV12",
                YuvPlane {
                    ptr: self.nv12_uv.as_ptr(),
                    len: semi_len,
                    row_stride: self.uv_stride,
                    pixel_stride: 2,
                },
                YuvPlane {
                    ptr: nv12_v_ptr,
                    len: semi_len,
                    row_stride: self.uv_stride,
                    pixel_stride: 2,
                },
            ),
            (
                "NV21",
                YuvPlane {
                    ptr: nv21_u_ptr,
                    len: semi_len,
                    row_stride: self.uv_stride,
                    pixel_stride: 2,
                },
                YuvPlane {
                    ptr: self.nv21_vu.as_ptr(),
                    len: semi_len,
                    row_stride: self.uv_stride,
                    pixel_stride: 2,
                },
            ),
            (
                "padded-3",
                YuvPlane {
                    ptr: self.u_pad.as_ptr(),
                    len: self.u_pad.len(),
                    row_stride: self.pad_stride,
                    pixel_stride: 3,
                },
                YuvPlane {
                    ptr: self.v_pad.as_ptr(),
                    len: self.v_pad.len(),
                    row_stride: self.pad_stride,
                    pixel_stride: 3,
                },
            ),
        ]
    }
}

/// Unfused 5-pass reference pipeline mirroring the original implementation.
unsafe fn reference_convert(
    y: YuvPlane,
    u: YuvPlane,
    v: YuvPlane,
    cfg: CameraConvertConfig,
) -> Vec<u8> {
    let mut unpacked = OwnedI420::new(cfg.src_width, cfg.src_height);
    let full_src = CropRect {
        x: 0,
        y: 0,
        width: cfg.src_width,
        height: cfg.src_height,
    };
    // SAFETY: Caller passes valid test planes.
    unsafe { android420_to_i420(y, u, v, full_src, &mut unpacked.as_mut()) }.expect("ref unpack");

    let (rot_w, rot_h) = cfg.rotation.rotated_dims(cfg.src_width, cfg.src_height);
    let rotated = if cfg.rotation == RotationMode::Rotate0 {
        unpacked
    } else {
        let mut r = OwnedI420::new(rot_w, rot_h);
        i420_rotate(&unpacked.view(full_src), &mut r.as_mut(), cfg.rotation).expect("ref rotate");
        r
    };

    let crop = compute_center_crop(rot_w, rot_h, cfg.dst_width, cfg.dst_height);
    let cropped = rotated.view(crop);
    let full_dst = CropRect {
        x: 0,
        y: 0,
        width: cfg.dst_width,
        height: cfg.dst_height,
    };
    let scaled_holder;
    let post_scale = if crop.width == cfg.dst_width && crop.height == cfg.dst_height {
        cropped
    } else {
        let mut s = OwnedI420::new(cfg.dst_width, cfg.dst_height);
        i420_scale(&cropped, &mut s.as_mut(), cfg.filter).expect("ref scale");
        scaled_holder = s;
        scaled_holder.view(full_dst)
    };

    let mirrored_holder;
    let final_i420 = if cfg.mirror_horizontal {
        let mut m = OwnedI420::new(cfg.dst_width, cfg.dst_height);
        i420_mirror(&post_scale, &mut m.as_mut()).expect("ref mirror");
        mirrored_holder = m;
        mirrored_holder.view(full_dst)
    } else {
        post_scale
    };

    encode_ref_output(&final_i420, cfg)
}

fn encode_ref_output(src: &I420Planes<'_>, cfg: CameraConvertConfig) -> Vec<u8> {
    let layout = cfg
        .output_format
        .layout(cfg.dst_width, cfg.dst_height)
        .expect("ref layout");
    let mut dst = vec![0u8; layout.bytes_written];
    match cfg.output_format {
        OutputPixelFormat::Nv12 => {
            let (dy, duv) = dst.split_at_mut(layout.uv_offset);
            i420_to_nv12(src, dy, layout.stride_y, duv, layout.stride_uv).unwrap();
        }
        OutputPixelFormat::Yu12 => {
            let uv_len = layout.stride_uv * cfg.dst_height.div_ceil(2);
            let (dy, rest) = dst.split_at_mut(layout.uv_offset);
            let (du, dv) = rest.split_at_mut(uv_len);
            let mut out = I420PlanesMut {
                y: dy,
                stride_y: layout.stride_y,
                u: du,
                stride_u: layout.stride_uv,
                v: dv,
                stride_v: layout.stride_uv,
                width: cfg.dst_width,
                height: cfg.dst_height,
            };
            i420_copy(src, &mut out).unwrap();
        }
        OutputPixelFormat::Yuyv => i420_to_yuy2(src, &mut dst, layout.stride_y).unwrap(),
    }
    dst
}

#[test]
fn fused_pipeline_matches_reference_byte_for_byte_across_all_layouts_and_transforms() {
    let fixture = InputFixture::new(24, 16);
    let y_plane = fixture.y_plane();
    let inputs = fixture.chroma_variants();
    let mut scratch = CameraConvertScratch::new();

    for (in_name, u_p, v_p) in inputs {
        for rot in [
            RotationMode::Rotate0,
            RotationMode::Rotate90,
            RotationMode::Rotate180,
            RotationMode::Rotate270,
        ] {
            let (rw, rh) = rot.rotated_dims(fixture.src_w, fixture.src_h);
            // Cover exact match, pure center crop, pure scale, and center crop + scale.
            for (dst_w, dst_h) in [(rw, rh), (16, 16), (rw / 2, rh / 2), (10, 12)] {
                for mirror_horizontal in [false, true] {
                    for output_format in [
                        OutputPixelFormat::Nv12,
                        OutputPixelFormat::Yu12,
                        OutputPixelFormat::Yuyv,
                    ] {
                        let cfg = CameraConvertConfig {
                            src_width: fixture.src_w,
                            src_height: fixture.src_h,
                            dst_width: dst_w,
                            dst_height: dst_h,
                            rotation: rot,
                            mirror_horizontal,
                            output_format,
                            filter: ScaleFilter::Bilinear,
                        };
                        let layout = output_format.layout(dst_w, dst_h).unwrap();
                        let mut got = vec![0x77u8; layout.bytes_written];
                        // SAFETY: Fixture planes outlive both calls and do not overlap `got`.
                        let (got_layout, expected) = unsafe {
                            let lay = convert_android_yuv420_to_output(
                                y_plane,
                                u_p,
                                v_p,
                                cfg,
                                &mut scratch,
                                &mut got,
                            )
                            .expect("fused convert");
                            (lay, reference_convert(y_plane, u_p, v_p, cfg))
                        };
                        assert_eq!(got_layout, layout);
                        assert_eq!(
                            got, expected,
                            "pixel mismatch: in={in_name} rot={rot:?} dst={dst_w}x{dst_h} mirror={mirror_horizontal} out={output_format:?}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn direct_one_pass_camera_paths_allocate_zero_scratch() {
    let fixture = InputFixture::new(24, 16);
    let y_plane = fixture.y_plane();
    let inputs = fixture.chroma_variants();
    let (_, u_i420, v_i420) = inputs[0];
    let (_, u_nv12, v_nv12) = inputs[1];

    let cases = [
        (
            u_nv12,
            v_nv12,
            RotationMode::Rotate0,
            false,
            OutputPixelFormat::Nv12,
            (24, 16),
        ),
        (
            u_nv12,
            v_nv12,
            RotationMode::Rotate0,
            true,
            OutputPixelFormat::Nv12,
            (24, 16),
        ),
        (
            u_nv12,
            v_nv12,
            RotationMode::Rotate180,
            true,
            OutputPixelFormat::Nv12,
            (24, 16),
        ),
        (
            u_nv12,
            v_nv12,
            RotationMode::Rotate90,
            false,
            OutputPixelFormat::Yu12,
            (16, 24),
        ),
        (
            u_nv12,
            v_nv12,
            RotationMode::Rotate270,
            true,
            OutputPixelFormat::Yu12,
            (16, 24),
        ),
        (
            u_i420,
            v_i420,
            RotationMode::Rotate0,
            true,
            OutputPixelFormat::Yu12,
            (24, 16),
        ),
        (
            u_i420,
            v_i420,
            RotationMode::Rotate0,
            false,
            OutputPixelFormat::Yuyv,
            (24, 16),
        ),
        (
            u_i420,
            v_i420,
            RotationMode::Rotate0,
            false,
            OutputPixelFormat::Yu12,
            (12, 8),
        ),
    ];
    for (u_p, v_p, rot, mirror, out_fmt, (dst_w, dst_h)) in cases {
        let mut scratch = CameraConvertScratch::new();
        let layout = out_fmt.layout(dst_w, dst_h).unwrap();
        let mut out = vec![0u8; layout.bytes_written];
        let cfg = CameraConvertConfig {
            src_width: fixture.src_w,
            src_height: fixture.src_h,
            dst_width: dst_w,
            dst_height: dst_h,
            rotation: rot,
            mirror_horizontal: mirror,
            output_format: out_fmt,
            filter: ScaleFilter::Bilinear,
        };
        // SAFETY: Fixture planes outlive call and do not overlap `out`.
        unsafe { convert_android_yuv420_to_output(y_plane, u_p, v_p, cfg, &mut scratch, &mut out) }
            .expect("direct 1-pass");
        assert_eq!(
            scratch.capacities(),
            [0, 0],
            "expected zero scratch for {out_fmt:?} {rot:?} mirror={mirror} dst={dst_w}x{dst_h}"
        );
    }
}
