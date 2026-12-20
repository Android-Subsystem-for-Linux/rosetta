//! Safe Rust wrappers over bindgen-generated `libyuv` (`libyuv.so`) SIMD routines:
//! 32bpp `BGRA <-> RGBA` swizzling (`ARGBToABGR`), Android `YUV_420_888 -> NV12`
//! plane conversion, and reusable zero-per-frame-allocation camera frame conversion
//! (`Android420ToI420`, `I420Rotate`, `I420Scale`, `I420Mirror`, `I420ToNV12`, `I420ToYUY2`).

mod camera;
#[cfg(test)]
mod camera_tests;
mod i420;

use std::ffi::c_int;

pub use camera::{
    CameraConvertConfig, CameraConvertScratch, ConvertedFrameLayout, OutputPixelFormat,
    compute_center_crop, convert_android_yuv420_to_output,
};
pub use i420::{
    I420Planes, I420PlanesMut, RotationMode, ScaleFilter, android420_to_i420, i420_copy,
    i420_mirror, i420_rotate, i420_scale, i420_to_nv12, i420_to_yuy2,
};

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

struct CroppedYuvParams {
    src_y: *const u8,
    src_u: *const u8,
    src_v: *const u8,
    y_stride: c_int,
    u_stride: c_int,
    v_stride: c_int,
    uv_px_stride: c_int,
    width: c_int,
    height: c_int,
    uv_w: usize,
    uv_h: usize,
    dst_uv_stride: c_int,
}

unsafe fn dispatch_android420_to_nv12(
    p: &CroppedYuvParams,
    dst_y: *mut u8,
    dst_uv: *mut u8,
) -> c_int {
    if p.uv_px_stride == 1 {
        // SAFETY: Planar I420/YV12 source and destination bounds were verified by caller.
        return unsafe {
            sys::I420ToNV12(
                p.src_y,
                p.y_stride,
                p.src_u,
                p.u_stride,
                p.src_v,
                p.v_stride,
                dst_y,
                p.width,
                dst_uv,
                p.dst_uv_stride,
                p.width,
                p.height,
            )
        };
    }
    if p.uv_px_stride == 2 && p.u_stride == p.v_stride && p.src_u.wrapping_add(1) == p.src_v {
        // SAFETY: Semi-planar NV12 (`src_v == src_u + 1`) sharing one backing allocation.
        return unsafe {
            sys::NV12Copy(
                p.src_y,
                p.y_stride,
                p.src_u,
                p.u_stride,
                dst_y,
                p.width,
                dst_uv,
                p.dst_uv_stride,
                p.width,
                p.height,
            )
        };
    }
    if p.uv_px_stride == 2 && p.u_stride == p.v_stride && p.src_v.wrapping_add(1) == p.src_u {
        // SAFETY: Semi-planar NV21 (`src_u == src_v + 1`); `NV12ToNV21` (`NV21ToNV12`) swaps each
        // `(V, U)` pair into `(U, V)` while copying `Y`.
        return unsafe {
            sys::NV12ToNV21(
                p.src_y,
                p.y_stride,
                p.src_v,
                p.v_stride,
                dst_y,
                p.width,
                dst_uv,
                p.dst_uv_stride,
                p.width,
                p.height,
            )
        };
    }
    // SAFETY: Caller verified all source and destination bounds for general stride conversion.
    unsafe { dispatch_android420_general(p, dst_y, dst_uv) }
}

unsafe fn dispatch_android420_general(
    p: &CroppedYuvParams,
    dst_y: *mut u8,
    dst_uv: *mut u8,
) -> c_int {
    let uv_w_i32 = p.uv_w as c_int;
    let uv_h_i32 = p.uv_h as c_int;
    let mut tmp_u = vec![0u8; p.uv_w * p.uv_h];
    let mut tmp_v = vec![0u8; p.uv_w * p.uv_h];
    // SAFETY: General Android420 source planes and planar scratch buffers verified by caller.
    let rc = unsafe {
        sys::Android420ToI420(
            p.src_y,
            p.y_stride,
            p.src_u,
            p.u_stride,
            p.src_v,
            p.v_stride,
            p.uv_px_stride,
            dst_y,
            p.width,
            tmp_u.as_mut_ptr(),
            uv_w_i32,
            tmp_v.as_mut_ptr(),
            uv_w_i32,
            p.width,
            p.height,
        )
    };
    if rc == 0 {
        // SAFETY: `tmp_u`/`tmp_v` hold `uv_w * uv_h` bytes and `dst_uv` holds `dst_uv_stride * uv_h`.
        unsafe {
            sys::MergeUVPlane(
                tmp_u.as_ptr(),
                uv_w_i32,
                tmp_v.as_ptr(),
                uv_w_i32,
                dst_uv,
                p.dst_uv_stride,
                uv_w_i32,
                uv_h_i32,
            );
        }
    }
    rc
}

/// Converts cropped Android `YUV_420_888` planes (`Y`, `U`, `V` with planar I420, semi-planar
/// NV12/NV21, or arbitrary chroma pixel stride) into contiguous NV12 (`Y` + interleaved `UV`)
/// directly at raw pointer `dst` without creating a Rust `&mut [u8]` reference (safe for
/// `MAP_SHARED` memory concurrently mapped by another process).
///
/// # Safety
/// - `y.ptr`, `u.ptr`, and `v.ptr` must each point to valid readable memory of at least `len` bytes
///   for the duration of the call. When `u` and `v` describe an interleaved semi-planar buffer
///   (`pixel_stride == 2`, identical `row_stride`, pointers offset by 1 byte), both pointers must
///   lie within the same backing allocation covering every interleaved `(U, V)` byte pair.
/// - `dst` must be non-null and point to valid writable memory of at least `dst_len` bytes for the
///   duration of the call, non-overlapping with the source planes.
pub unsafe fn android420_to_nv12_ptr(
    y: YuvPlane,
    u: YuvPlane,
    v: YuvPlane,
    crop: CropRect,
    dst: *mut u8,
    dst_len: usize,
) -> Result<(), String> {
    if dst.is_null() {
        return Err("NV12 destination pointer is null".into());
    }
    if crop.width == 0 || crop.height == 0 {
        return Err(format!("invalid empty crop {}x{}", crop.width, crop.height));
    }
    if y.pixel_stride != 1 {
        return Err(format!("unsupported Y pixel stride {}", y.pixel_stride));
    }
    if u.pixel_stride == 0 || u.pixel_stride != v.pixel_stride {
        return Err(format!(
            "mismatched UV pixel strides u={} v={}",
            u.pixel_stride, v.pixel_stride
        ));
    }

    let uv_w = crop.width.div_ceil(2);
    let uv_h = crop.height.div_ceil(2);
    let y_size = crop
        .width
        .checked_mul(crop.height)
        .ok_or_else(|| "NV12 Y plane size overflow".to_string())?;
    let uv_row_bytes = uv_w
        .checked_mul(2)
        .ok_or_else(|| "NV12 UV stride overflow".to_string())?;
    let uv_size = uv_row_bytes
        .checked_mul(uv_h)
        .ok_or_else(|| "NV12 UV plane size overflow".to_string())?;
    let total = y_size
        .checked_add(uv_size)
        .ok_or_else(|| "NV12 total buffer size overflow".to_string())?;
    if dst_len < total {
        return Err(format!("NV12 destination too small: {dst_len} < {total}"));
    }

    let y_off = plane_bounds(y, crop.x, crop.y, crop.width, crop.height, "Y")?;
    let chroma_x = crop.x / 2;
    let chroma_y = crop.y / 2;
    let u_off = plane_bounds(u, chroma_x, chroma_y, uv_w, uv_h, "U")?;
    let v_off = plane_bounds(v, chroma_x, chroma_y, uv_w, uv_h, "V")?;

    // SAFETY: `y_off`, `u_off`, `v_off` were bounds-checked against each plane's length above.
    let (src_y, src_u, src_v) = unsafe { (y.ptr.add(y_off), u.ptr.add(u_off), v.ptr.add(v_off)) };
    let params = CroppedYuvParams {
        src_y,
        src_u,
        src_v,
        y_stride: to_c_int(y.row_stride, "y_row_stride")?,
        u_stride: to_c_int(u.row_stride, "u_row_stride")?,
        v_stride: to_c_int(v.row_stride, "v_row_stride")?,
        uv_px_stride: to_c_int(u.pixel_stride, "uv_pixel_stride")?,
        width: to_c_int(crop.width, "crop_w")?,
        height: to_c_int(crop.height, "crop_h")?,
        uv_w,
        uv_h,
        dst_uv_stride: to_c_int(uv_row_bytes, "uv_row_bytes")?,
    };
    // SAFETY: `y_size <= total <= dst_len` and caller guarantees `dst` covers `dst_len` writable bytes.
    let dst_uv = unsafe { dst.add(y_size) };
    // SAFETY: Source/destination bounds and strides were validated above.
    let rc = unsafe { dispatch_android420_to_nv12(&params, dst, dst_uv) };
    if rc != 0 {
        return Err(format!(
            "libyuv Android420->NV12 conversion failed (rc={rc})"
        ));
    }
    Ok(())
}

/// Converts cropped Android `YUV_420_888` planes (`Y`, `U`, `V` with planar I420, semi-planar
/// NV12/NV21, or arbitrary chroma pixel stride) into contiguous NV12 (`Y` + interleaved `UV`)
/// using `libyuv` SIMD routines.
///
/// # Safety
/// `y.ptr`, `u.ptr`, and `v.ptr` must each point to valid readable memory of at least `len` bytes
/// for the duration of the call. When `u` and `v` describe an interleaved semi-planar buffer
/// (`pixel_stride == 2`, identical `row_stride`, pointers offset by 1 byte), both pointers must
/// lie within the same backing allocation covering every interleaved `(U, V)` byte pair.
pub unsafe fn android420_to_nv12(
    y: YuvPlane,
    u: YuvPlane,
    v: YuvPlane,
    crop: CropRect,
    dst: &mut [u8],
) -> Result<(), String> {
    // SAFETY: `dst` provides `dst.len()` valid writable bytes non-overlapping with source planes;
    // caller upholds the source-plane invariants of `android420_to_nv12_ptr`.
    unsafe { android420_to_nv12_ptr(y, u, v, crop, dst.as_mut_ptr(), dst.len()) }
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

    fn expected_nv12(full_w: usize, crop: CropRect) -> Vec<u8> {
        let mut out = Vec::new();
        for row in 0..crop.height {
            for col in 0..crop.width {
                out.push(((crop.y + row) * full_w + (crop.x + col)) as u8);
            }
        }
        let uv_w = crop.width.div_ceil(2);
        let uv_h = crop.height.div_ceil(2);
        for row in 0..uv_h {
            for col in 0..uv_w {
                let cx = crop.x / 2 + col;
                let cy = crop.y / 2 + row;
                out.push((0x40 + cy * 17 + cx * 3) as u8);
                out.push((0xa0 + cy * 19 + cx * 5) as u8);
            }
        }
        out
    }

    fn check_layout(
        y_plane: YuvPlane,
        u_plane: YuvPlane,
        v_plane: YuvPlane,
        crop: CropRect,
        expected: &[u8],
        label: &str,
    ) {
        let mut out = vec![0x55u8; expected.len()];
        // SAFETY: Test buffers outlive the call.
        unsafe { android420_to_nv12(y_plane, u_plane, v_plane, crop, &mut out) }
            .unwrap_or_else(|e| panic!("{label} failed: {e}"));
        assert_eq!(
            out, expected,
            "{label} mismatch for crop {}x{}",
            crop.width, crop.height
        );
    }

    #[test]
    fn android420_to_nv12_handles_i420_nv12_nv21_and_padded_chroma_with_crop() {
        let full_w = 24usize;
        let full_h = 16usize;
        let y_stride = 32usize;
        let mut y_buf = vec![0xeeu8; y_stride * full_h];
        for r in 0..full_h {
            for c in 0..full_w {
                y_buf[r * y_stride + c] = (r * full_w + c) as u8;
            }
        }
        let y_plane = YuvPlane {
            ptr: y_buf.as_ptr(),
            len: y_buf.len(),
            row_stride: y_stride,
            pixel_stride: 1,
        };

        let full_uv_w = full_w / 2;
        let full_uv_h = full_h / 2;
        let crops = [
            CropRect {
                x: 0,
                y: 0,
                width: full_w,
                height: full_h,
            },
            CropRect {
                x: 4,
                y: 2,
                width: 17,
                height: 11,
            },
        ];

        for crop in crops {
            let expected = expected_nv12(full_w, crop);

            // 1. Planar I420 (`pixel_stride = 1`).
            let (u_stride, v_stride) = (16usize, 20usize);
            let mut u_i420 = vec![0u8; u_stride * full_uv_h];
            let mut v_i420 = vec![0u8; v_stride * full_uv_h];
            for r in 0..full_uv_h {
                for c in 0..full_uv_w {
                    u_i420[r * u_stride + c] = (0x40 + r * 17 + c * 3) as u8;
                    v_i420[r * v_stride + c] = (0xa0 + r * 19 + c * 5) as u8;
                }
            }
            check_layout(
                y_plane,
                YuvPlane {
                    ptr: u_i420.as_ptr(),
                    len: u_i420.len(),
                    row_stride: u_stride,
                    pixel_stride: 1,
                },
                YuvPlane {
                    ptr: v_i420.as_ptr(),
                    len: v_i420.len(),
                    row_stride: v_stride,
                    pixel_stride: 1,
                },
                crop,
                &expected,
                "I420",
            );

            // 2. Semi-planar NV12 with Android's `len = plane_bytes - 1` reporting quirk.
            let uv_stride = full_uv_w * 2;
            let mut nv12_uv = vec![0u8; uv_stride * full_uv_h];
            let mut nv21_vu = vec![0u8; uv_stride * full_uv_h];
            for r in 0..full_uv_h {
                for c in 0..full_uv_w {
                    let u_val = (0x40 + r * 17 + c * 3) as u8;
                    let v_val = (0xa0 + r * 19 + c * 5) as u8;
                    nv12_uv[r * uv_stride + c * 2] = u_val;
                    nv12_uv[r * uv_stride + c * 2 + 1] = v_val;
                    nv21_vu[r * uv_stride + c * 2] = v_val;
                    nv21_vu[r * uv_stride + c * 2 + 1] = u_val;
                }
            }
            // SAFETY: Both `nv12_uv` and `nv21_vu` have length >= 2.
            let (nv12_v_ptr, nv21_u_ptr) =
                unsafe { (nv12_uv.as_ptr().add(1), nv21_vu.as_ptr().add(1)) };
            check_layout(
                y_plane,
                YuvPlane {
                    ptr: nv12_uv.as_ptr(),
                    len: nv12_uv.len() - 1,
                    row_stride: uv_stride,
                    pixel_stride: 2,
                },
                YuvPlane {
                    ptr: nv12_v_ptr,
                    len: nv12_uv.len() - 1,
                    row_stride: uv_stride,
                    pixel_stride: 2,
                },
                crop,
                &expected,
                "NV12",
            );

            // 3. Semi-planar NV21 (`V` precedes `U`).
            check_layout(
                y_plane,
                YuvPlane {
                    ptr: nv21_u_ptr,
                    len: nv21_vu.len() - 1,
                    row_stride: uv_stride,
                    pixel_stride: 2,
                },
                YuvPlane {
                    ptr: nv21_vu.as_ptr(),
                    len: nv21_vu.len() - 1,
                    row_stride: uv_stride,
                    pixel_stride: 2,
                },
                crop,
                &expected,
                "NV21",
            );

            // 4. Padded chroma pixel stride (`pixel_stride = 3`).
            let pad_stride = full_uv_w * 3 + 5;
            let mut u_pad = vec![0xccu8; pad_stride * full_uv_h];
            let mut v_pad = vec![0xddu8; pad_stride * full_uv_h];
            for r in 0..full_uv_h {
                for c in 0..full_uv_w {
                    u_pad[r * pad_stride + c * 3] = (0x40 + r * 17 + c * 3) as u8;
                    v_pad[r * pad_stride + c * 3] = (0xa0 + r * 19 + c * 5) as u8;
                }
            }
            check_layout(
                y_plane,
                YuvPlane {
                    ptr: u_pad.as_ptr(),
                    len: u_pad.len(),
                    row_stride: pad_stride,
                    pixel_stride: 3,
                },
                YuvPlane {
                    ptr: v_pad.as_ptr(),
                    len: v_pad.len(),
                    row_stride: pad_stride,
                    pixel_stride: 3,
                },
                crop,
                &expected,
                "padded-3",
            );
        }
    }

    #[test]
    fn android420_to_nv12_ptr_validates_null_and_length() {
        let y_buf = [0x11u8; 16];
        let u_buf = [0x22u8; 4];
        let v_buf = [0x33u8; 4];
        let y = YuvPlane {
            ptr: y_buf.as_ptr(),
            len: y_buf.len(),
            row_stride: 4,
            pixel_stride: 1,
        };
        let u = YuvPlane {
            ptr: u_buf.as_ptr(),
            len: u_buf.len(),
            row_stride: 2,
            pixel_stride: 1,
        };
        let v = YuvPlane {
            ptr: v_buf.as_ptr(),
            len: v_buf.len(),
            row_stride: 2,
            pixel_stride: 1,
        };
        let crop = CropRect {
            x: 0,
            y: 0,
            width: 4,
            height: 4,
        };
        // SAFETY: Null destination pointer is rejected before any write.
        let null_err = unsafe { android420_to_nv12_ptr(y, u, v, crop, std::ptr::null_mut(), 24) };
        assert!(null_err.is_err());

        let mut small = [0u8; 23];
        // SAFETY: `small` is valid for 23 bytes; function rejects undersized destination.
        let short_err =
            unsafe { android420_to_nv12_ptr(y, u, v, crop, small.as_mut_ptr(), small.len()) };
        assert!(short_err.is_err());
    }
}
