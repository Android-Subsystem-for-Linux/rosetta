//! Safe Rust wrappers over bindgen-generated `libyuv` (`libyuv.so`) SIMD routines:
//! 32bpp `BGRA <-> RGBA` swizzling (`ARGBToABGR`), Android `YUV_420_888 -> NV12`
//! plane conversion, and reusable zero-per-frame-allocation camera frame conversion
//! (`Android420ToI420Rotate`, `I420Rotate`, `I420Scale`, `I420Mirror`, `NV12Mirror`,
//! `I420ToNV12`, `I420ToYUY2`).

mod camera;
#[cfg(test)]
mod camera_diff_tests;
#[cfg(test)]
mod camera_tests;
mod i420;
mod nv12;

use std::ffi::c_int;

pub use camera::{
    CameraConvertConfig, CameraConvertScratch, ConvertedFrameLayout, OutputPixelFormat,
    compute_center_crop, convert_android_yuv420_to_output,
};
pub use i420::{
    I420Planes, I420PlanesMut, RotationMode, ScaleFilter, android420_to_i420, i420_copy,
    i420_mirror, i420_rotate, i420_scale, i420_to_nv12, i420_to_yuy2,
};
pub use nv12::{android420_to_nv12, android420_to_nv12_ptr};

#[allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code
)]
pub(crate) mod sys {
    include!(concat!(env!("OUT_DIR"), "/libyuv_sys.rs"));
}

/// Crop rectangle in luma pixel coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CropRect {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

/// Raw plane descriptor matching Android NDK `AImage_getPlane*` metadata.
#[derive(Clone, Copy, Debug)]
pub struct YuvPlane {
    pub ptr: *const u8,
    pub len: usize,
    pub row_stride: usize,
    pub pixel_stride: usize,
}

/// Copies 32bpp pixels from `src` to `dst` while swapping R and B channels (`BGRA <-> RGBA`),
/// preserving G and A via `libyuv::ARGBToABGR` (NEON/SVE2 on AArch64, SSE/AVX2 on x86_64).
pub fn copy_swizzle_bgra_to_rgba_row(src: &[u8], dst: &mut [u8]) {
    let len = src.len().min(dst.len()) & !3;
    let pixels = len / 4;
    if pixels == 0 {
        return;
    }
    let stride = c_int::try_from(len).expect("row byte length fits in c_int");
    let width = pixels as c_int;
    // SAFETY: `len == pixels * 4` does not exceed `src.len()` or `dst.len()`;
    // `ARGBToABGR` reads/writes exactly `width * 4` bytes for 1 row (in libyuv little-endian
    // naming, `ARGB` is `[B,G,R,A]` in memory and `ABGR` is `[R,G,B,A]`).
    let rc = unsafe { sys::ARGBToABGR(src.as_ptr(), stride, dst.as_mut_ptr(), stride, width, 1) };
    debug_assert_eq!(rc, 0, "libyuv::ARGBToABGR failed (rc={rc})");
}

pub(crate) fn plane_bounds(
    plane: YuvPlane,
    start_x: usize,
    start_y: usize,
    cols: usize,
    rows: usize,
    label: &str,
) -> Result<usize, String> {
    if plane.ptr.is_null() {
        return Err(format!("libyuv {label} plane pointer is null"));
    }
    let start_off = start_y
        .checked_mul(plane.row_stride)
        .and_then(|o| {
            start_x
                .checked_mul(plane.pixel_stride)
                .and_then(|x| o.checked_add(x))
        })
        .ok_or_else(|| format!("libyuv {label} plane offset overflow"))?;
    let last_byte = (rows - 1)
        .checked_mul(plane.row_stride)
        .and_then(|o| start_off.checked_add(o))
        .and_then(|o| {
            (cols - 1)
                .checked_mul(plane.pixel_stride)
                .and_then(|x| o.checked_add(x))
        })
        .ok_or_else(|| format!("libyuv {label} plane bounds overflow"))?;
    if last_byte >= plane.len {
        return Err(format!(
            "libyuv {label} plane out of bounds: last_byte={last_byte} >= len={}",
            plane.len
        ));
    }
    Ok(start_off)
}

pub(crate) fn to_c_int(value: usize, name: &str) -> Result<c_int, String> {
    c_int::try_from(value).map_err(|_| format!("libyuv {name}={value} overflows c_int"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argb_to_abgr_swizzle_covers_all_tail_sizes() {
        for pixels in [0usize, 1, 3, 4, 7, 15, 16, 17, 19, 31, 32, 33, 65] {
            let mut src = Vec::with_capacity(pixels * 4);
            let mut expected = Vec::with_capacity(pixels * 4);
            for i in 0..pixels {
                let b = (i.wrapping_mul(7) & 0xff) as u8;
                let g = (i.wrapping_mul(13) & 0xff) as u8;
                let r = (i.wrapping_mul(29) & 0xff) as u8;
                let a = (i.wrapping_mul(41) & 0xff) as u8;
                src.extend_from_slice(&[b, g, r, a]);
                expected.extend_from_slice(&[r, g, b, a]);
            }
            let mut dst = vec![0xaa; pixels * 4];
            copy_swizzle_bgra_to_rgba_row(&src, &mut dst);
            assert_eq!(dst, expected, "mismatch for {pixels} pixels");
        }
    }
}
