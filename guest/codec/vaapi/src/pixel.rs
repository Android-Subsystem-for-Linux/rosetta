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
    let uv_w = region.width & !1;
    let uv_sx = region.src_x & !1;
    let uv_dx = region.dst_x & !1;
    for r in 0..(region.height / 2) {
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
    let uv_w = width / 2;
    let uv_h = height / 2;
    for y in 0..uv_h {
        let s0 = (y * 2) * src_stride;
        let s1 = (y * 2 + 1) * src_stride;
        let d_row = dst_uv_offset + y * dst_stride_uv;
        if s1 + uv_w * 8 > src.len() || d_row + uv_w * 2 > dst.len() {
            break;
        }
        for x in 0..uv_w {
            let px = x * 8;
            let (r0, g0, b0) = read_rgb(&src[s0 + px..s0 + px + 4]);
            let (r1, g1, b1) = read_rgb(&src[s0 + px + 4..s0 + px + 8]);
            let (r2, g2, b2) = read_rgb(&src[s1 + px..s1 + px + 4]);
            let (r3, g3, b3) = read_rgb(&src[s1 + px + 4..s1 + px + 8]);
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
}
