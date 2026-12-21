//! CPU pixel-plane rectangular copy and 32-bit RGB to NV12 conversion primitives used by
//! `vaPutImage`, `vaGetImage`, and MMAP encoder fallback upload.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rgb32Order {
    Bgra,
    Rgba,
    Argb,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PlaneRegion {
    pub src_x: usize,
    pub src_y: usize,
    pub dst_x: usize,
    pub dst_y: usize,
    pub width: usize,
    pub height: usize,
}

/// Copies a cropped region of a coded semi-planar NV12/P010 surface into a tightly packed
/// destination `VAImage` buffer, honoring coded `uv_offset`, `offset_y`, and `crop_{x,y,w,h}`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CodedReadbackLayout {
    pub width: u32,
    pub height: u32,
    pub offset_y: u32,
    pub stride_y: u32,
    pub stride_uv: u32,
    pub uv_offset: u32,
    pub crop_x: u32,
    pub crop_y: u32,
    pub crop_w: u32,
    pub crop_h: u32,
    pub bpp: usize,
}

#[cfg(any(all(target_os = "linux", not(test)), test))]
pub(crate) fn copy_coded_semiplanar_readback(
    src: &[u8],
    dst: &mut [u8],
    layout: CodedReadbackLayout,
    rect: (u32, u32, u32, u32),
    img_dims: (u32, u32),
) {
    let (ux, uy, width, height) = rect;
    let (img_w, img_h) = img_dims;
    let visible_w = if layout.crop_w > 0 {
        layout
            .crop_w
            .min(layout.width.saturating_sub(layout.crop_x))
    } else {
        layout.width
    };
    let visible_h = if layout.crop_h > 0 {
        layout
            .crop_h
            .min(layout.height.saturating_sub(layout.crop_y))
    } else {
        layout.height
    };
    let copy_w = width.min(img_w).min(visible_w.saturating_sub(ux));
    let copy_h = height.min(img_h).min(visible_h.saturating_sub(uy));
    let src_x = layout.crop_x.saturating_add(ux);
    let src_y = layout.crop_y.saturating_add(uy);
    let bpp = layout.bpp.max(1);
    let dst_pitch = (img_w as usize) * bpp;
    let dst_uv_pitch = (img_w.div_ceil(2) as usize) * 2 * bpp;
    let row_bytes = (copy_w as usize) * bpp;
    let uv_row_bytes = ((copy_w.div_ceil(2) as usize) * 2 * bpp).min(dst_uv_pitch);
    let x_bytes = (src_x as usize) * bpp;
    let uv_x_bytes = ((src_x & !1) as usize) * bpp;

    for r in 0..(copy_h as usize) {
        let s_off = (layout.offset_y as usize)
            .saturating_add((src_y as usize + r) * (layout.stride_y as usize))
            .saturating_add(x_bytes);
        let d_off = r * dst_pitch;
        if s_off + row_bytes <= src.len() && d_off + row_bytes <= dst.len() {
            dst[d_off..d_off + row_bytes].copy_from_slice(&src[s_off..s_off + row_bytes]);
        }
    }
    let dst_uv_base = dst_pitch * (img_h as usize);
    let src_uv_base = layout.uv_offset as usize;
    let uv_rows = copy_h.div_ceil(2) as usize;
    for r in 0..uv_rows {
        let s_off = src_uv_base
            .saturating_add(((src_y / 2) as usize + r) * (layout.stride_uv as usize))
            .saturating_add(uv_x_bytes);
        let d_off = dst_uv_base + r * dst_uv_pitch;
        if s_off + uv_row_bytes <= src.len() && d_off + uv_row_bytes <= dst.len() {
            dst[d_off..d_off + uv_row_bytes].copy_from_slice(&src[s_off..s_off + uv_row_bytes]);
        }
    }
}

pub(crate) fn copy_nv12_region(
    src: &[u8],
    src_pitch: usize,
    src_uv_off: usize,
    dst: &mut [u8],
    dst_pitch: usize,
    dst_uv_off: usize,
    region: PlaneRegion,
) {
    for r in 0..region.height {
        let s_off = (region.src_y + r) * src_pitch + region.src_x;
        let d_off = (region.dst_y + r) * dst_pitch + region.dst_x;
        if s_off + region.width <= src.len() && d_off + region.width <= dst.len() {
            dst[d_off..d_off + region.width].copy_from_slice(&src[s_off..s_off + region.width]);
        }
    }
    let uv_w = region.width.div_ceil(2) * 2;
    let uv_sx = region.src_x & !1;
    let uv_dx = region.dst_x & !1;
    for r in 0..region.height.div_ceil(2) {
        let s_off = src_uv_off + (region.src_y / 2 + r) * src_pitch + uv_sx;
        let d_off = dst_uv_off + (region.dst_y / 2 + r) * dst_pitch + uv_dx;
        if s_off + uv_w <= src.len() && d_off + uv_w <= dst.len() {
            dst[d_off..d_off + uv_w].copy_from_slice(&src[s_off..s_off + uv_w]);
        }
    }
}

pub(crate) fn copy_packed32_region(
    src: &[u8],
    src_pitch: usize,
    dst: &mut [u8],
    dst_pitch: usize,
    region: PlaneRegion,
) {
    let row_bytes = region.width.saturating_mul(4);
    let sx_bytes = region.src_x.saturating_mul(4);
    let dx_bytes = region.dst_x.saturating_mul(4);
    for r in 0..region.height {
        let s_off = (region.src_y + r) * src_pitch + sx_bytes;
        let d_off = (region.dst_y + r) * dst_pitch + dx_bytes;
        if s_off + row_bytes <= src.len() && d_off + row_bytes <= dst.len() {
            dst[d_off..d_off + row_bytes].copy_from_slice(&src[s_off..s_off + row_bytes]);
        }
    }
}

/// Converts packed 32-bit RGB pixels into limited-range BT.601 NV12 when `/dev/video33`
/// requires NV12 input for a CPU-uploaded RGB surface.
#[allow(
    clippy::too_many_arguments,
    reason = "explicit source/destination strides and offsets avoid allocating a parameter struct on the upload path"
)]
pub(crate) fn convert_rgb32_to_nv12(
    src: &[u8],
    src_stride: usize,
    width: usize,
    height: usize,
    order: Rgb32Order,
    dst: &mut [u8],
    dst_stride_y: usize,
    dst_uv_offset: usize,
    dst_stride_uv: usize,
) {
    let read_rgb = |p: &[u8]| -> (i32, i32, i32) {
        match order {
            Rgb32Order::Bgra => (i32::from(p[2]), i32::from(p[1]), i32::from(p[0])),
            Rgb32Order::Rgba => (i32::from(p[0]), i32::from(p[1]), i32::from(p[2])),
            Rgb32Order::Argb => (i32::from(p[1]), i32::from(p[2]), i32::from(p[3])),
        }
    };
    for y in 0..height {
        let s_row = y * src_stride;
        let d_row = y * dst_stride_y;
        if s_row + width * 4 > src.len() || d_row + width > dst.len() {
            break;
        }
        for x in 0..width {
            let (r, g, b) = read_rgb(&src[s_row + x * 4..s_row + x * 4 + 4]);
            let luma = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
            dst[d_row + x] = luma.clamp(16, 235) as u8;
        }
    }
    let uv_w = width.div_ceil(2);
    let uv_h = height.div_ceil(2);
    for y in 0..uv_h {
        let y0 = y * 2;
        let y1 = (y0 + 1).min(height - 1);
        let s0 = y0 * src_stride;
        let s1 = y1 * src_stride;
        let d_row = dst_uv_offset + y * dst_stride_uv;
        if s1 + width * 4 > src.len() || d_row + uv_w * 2 > dst.len() {
            break;
        }
        for x in 0..uv_w {
            let x0 = x * 2;
            let x1 = (x0 + 1).min(width - 1);
            let (r0, g0, b0) = read_rgb(&src[s0 + x0 * 4..s0 + x0 * 4 + 4]);
            let (r1, g1, b1) = read_rgb(&src[s0 + x1 * 4..s0 + x1 * 4 + 4]);
            let (r2, g2, b2) = read_rgb(&src[s1 + x0 * 4..s1 + x0 * 4 + 4]);
            let (r3, g3, b3) = read_rgb(&src[s1 + x1 * 4..s1 + x1 * 4 + 4]);
            let (r, g, b) = (
                (r0 + r1 + r2 + r3) >> 2,
                (g0 + g1 + g2 + g3) >> 2,
                (b0 + b1 + b2 + b3) >> 2,
            );
            let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
            let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
            dst[d_row + x * 2] = u.clamp(16, 240) as u8;
            dst[d_row + x * 2 + 1] = v.clamp(16, 240) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_upload_copy_and_bgra_to_nv12_conversion() {
        let src_bgra = [0xffu8; 4 * 2 * 4];
        let mut dst_bgra = vec![0u8; 4 * 2 * 4];
        copy_packed32_region(
            &src_bgra,
            16,
            &mut dst_bgra,
            16,
            PlaneRegion {
                src_x: 0,
                src_y: 0,
                dst_x: 0,
                dst_y: 0,
                width: 4,
                height: 2,
            },
        );
        assert_eq!(dst_bgra, src_bgra);

        let mut nv12 = vec![0u8; 4 * 2 + 4];
        convert_rgb32_to_nv12(&dst_bgra, 16, 4, 2, Rgb32Order::Bgra, &mut nv12, 4, 8, 4);
        assert_eq!(&nv12[..8], &[235; 8]);
        assert_eq!(&nv12[8..12], &[128, 128, 128, 128]);

        let mut nv12_copy = vec![0u8; 12];
        copy_nv12_region(
            &nv12,
            4,
            8,
            &mut nv12_copy,
            4,
            8,
            PlaneRegion {
                src_x: 0,
                src_y: 0,
                dst_x: 0,
                dst_y: 0,
                width: 4,
                height: 2,
            },
        );
        assert_eq!(nv12_copy, nv12);

        // Pure red encoded in BGRA, RGBA, and ARGB must yield identical NV12 planes.
        let red_cases = [
            (Rgb32Order::Bgra, [0x00, 0x00, 0xff, 0xff]),
            (Rgb32Order::Rgba, [0xff, 0x00, 0x00, 0xff]),
            (Rgb32Order::Argb, [0xff, 0xff, 0x00, 0x00]),
        ];
        let mut expected_red = None;
        for (order, px) in red_cases {
            let src: Vec<u8> = px.repeat(4 * 2);
            let mut out = vec![0u8; 12];
            convert_rgb32_to_nv12(&src, 16, 4, 2, order, &mut out, 4, 8, 4);
            assert_eq!(&out[..8], &[82; 8]);
            assert_eq!(&out[8..12], &[90, 240, 90, 240]);
            if let Some(prev) = expected_red.as_ref() {
                assert_eq!(&out, prev);
            } else {
                expected_red = Some(out);
            }
        }
    }

    #[test]
    fn coded_nv12_readback_1920x1080_in_1920x1088_has_zero_chroma_shift() {
        let coded_w = 1920u32;
        let coded_h = 1088u32;
        let vis_h = 1080u32;
        let uv_off = coded_w * coded_h;
        let mut src = vec![0u8; (coded_w * coded_h * 3 / 2) as usize];
        for r in 0..coded_h {
            let start = (r * coded_w) as usize;
            src[start..start + coded_w as usize].fill((r % 251) as u8);
        }
        for r in 0..(coded_h / 2) {
            let start = (uv_off + r * coded_w) as usize;
            for x in (0..coded_w as usize).step_by(2) {
                src[start + x] = ((r * 3 + 11) % 251) as u8;
                src[start + x + 1] = ((r * 7 + 29) % 251) as u8;
            }
        }
        let mut dst = vec![0u8; (coded_w * vis_h * 3 / 2) as usize];
        copy_coded_semiplanar_readback(
            &src,
            &mut dst,
            CodedReadbackLayout {
                width: coded_w,
                height: coded_h,
                offset_y: 0,
                stride_y: coded_w,
                stride_uv: coded_w,
                uv_offset: uv_off,
                crop_x: 0,
                crop_y: 0,
                crop_w: coded_w,
                crop_h: vis_h,
                bpp: 1,
            },
            (0, 0, coded_w, vis_h),
            (coded_w, vis_h),
        );
        assert_eq!(dst[0], 0);
        assert_eq!(dst[(1079 * coded_w) as usize], (1079 % 251) as u8);
        let dst_uv = (coded_w * vis_h) as usize;
        assert_eq!(dst[dst_uv], 11);
        assert_eq!(dst[dst_uv + 1], 29);
        let dst_uv_last = dst_uv + (539 * coded_w) as usize;
        assert_eq!(dst[dst_uv_last], ((539 * 3 + 11) % 251) as u8);
        assert_eq!(dst[dst_uv_last + 1], ((539 * 7 + 29) % 251) as u8);
    }

    #[test]
    fn odd_dimension_rgb32_to_nv12_populates_edge_chroma_sample() {
        let src: Vec<u8> = [0x00u8, 0x00, 0xff, 0xff].repeat(3 * 3);
        // 3x3 NV12 with stride_y=4, uv_offset=12, stride_uv=4 -> 2x2 UV samples (8 bytes).
        let mut out = vec![0u8; 20];
        convert_rgb32_to_nv12(&src, 12, 3, 3, Rgb32Order::Bgra, &mut out, 4, 12, 4);
        assert_eq!(&out[0..3], &[82, 82, 82]);
        assert_eq!(&out[8..11], &[82, 82, 82]);
        assert_eq!(&out[12..16], &[90, 240, 90, 240]);
        assert_eq!(&out[16..20], &[90, 240, 90, 240]);
    }
}
