//! Safe Rust wrappers for `libyuv` planar I420 conversion, rotation, scaling, mirroring,
//! and pixel-format packing routines.

use crate::{CropRect, YuvPlane, plane_bounds, sys, to_c_int};

/// Clockwise image rotation angle matching `libyuv::RotationMode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RotationMode {
    Rotate0,
    Rotate90,
    Rotate180,
    Rotate270,
}

impl RotationMode {
    /// Converts clockwise degrees (`0`, `90`, `180`, `270`) into a [`RotationMode`].
    pub fn from_degrees(degrees: u32) -> Result<Self, String> {
        match degrees {
            0 => Ok(Self::Rotate0),
            90 => Ok(Self::Rotate90),
            180 => Ok(Self::Rotate180),
            270 => Ok(Self::Rotate270),
            other => Err(format!(
                "unsupported rotation degrees {other} (expected 0/90/180/270)"
            )),
        }
    }

    fn to_sys(self) -> sys::RotationMode {
        match self {
            Self::Rotate0 => sys::kRotate0,
            Self::Rotate90 => sys::kRotate90,
            Self::Rotate180 => sys::kRotate180,
            Self::Rotate270 => sys::kRotate270,
        }
    }

    /// Returns output `(width, height)` after rotating an image of `(width, height)`.
    pub fn rotated_dims(self, width: usize, height: usize) -> (usize, usize) {
        match self {
            Self::Rotate0 | Self::Rotate180 => (width, height),
            Self::Rotate90 | Self::Rotate270 => (height, width),
        }
    }
}

/// Resampling filter matching `libyuv::FilterMode`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScaleFilter {
    None,
    Linear,
    #[default]
    Bilinear,
    Box,
}

impl ScaleFilter {
    fn to_sys(self) -> sys::FilterMode {
        match self {
            Self::None => sys::kFilterNone,
            Self::Linear => sys::kFilterLinear,
            Self::Bilinear => sys::kFilterBilinear,
            Self::Box => sys::kFilterBox,
        }
    }
}

/// Immutable borrowed planar I420 frame view.
#[derive(Clone, Debug)]
pub struct I420Planes<'a> {
    pub y: &'a [u8],
    pub stride_y: usize,
    pub u: &'a [u8],
    pub stride_u: usize,
    pub v: &'a [u8],
    pub stride_v: usize,
    pub width: usize,
    pub height: usize,
}

/// Mutable borrowed planar I420 frame view.
#[derive(Debug)]
pub struct I420PlanesMut<'a> {
    pub y: &'a mut [u8],
    pub stride_y: usize,
    pub u: &'a mut [u8],
    pub stride_u: usize,
    pub v: &'a mut [u8],
    pub stride_v: usize,
    pub width: usize,
    pub height: usize,
}

fn validate_slice_plane(
    len: usize,
    stride: usize,
    cols: usize,
    rows: usize,
    label: &str,
) -> Result<(), String> {
    if cols == 0 || rows == 0 {
        return Err(format!("libyuv {label} empty dimensions {cols}x{rows}"));
    }
    if stride < cols {
        return Err(format!("libyuv {label} stride {stride} < cols {cols}"));
    }
    let needed = (rows - 1)
        .checked_mul(stride)
        .and_then(|v| v.checked_add(cols))
        .ok_or_else(|| format!("libyuv {label} plane size overflow"))?;
    if len < needed {
        return Err(format!("libyuv {label} buffer too small: {len} < {needed}"));
    }
    Ok(())
}

fn validate_i420_src(src: &I420Planes<'_>, label: &str) -> Result<(), String> {
    let uv_w = src.width.div_ceil(2);
    let uv_h = src.height.div_ceil(2);
    validate_slice_plane(src.y.len(), src.stride_y, src.width, src.height, label)?;
    validate_slice_plane(src.u.len(), src.stride_u, uv_w, uv_h, label)?;
    validate_slice_plane(src.v.len(), src.stride_v, uv_w, uv_h, label)
}

fn validate_i420_dst(dst: &I420PlanesMut<'_>, label: &str) -> Result<(), String> {
    let uv_w = dst.width.div_ceil(2);
    let uv_h = dst.height.div_ceil(2);
    validate_slice_plane(dst.y.len(), dst.stride_y, dst.width, dst.height, label)?;
    validate_slice_plane(dst.u.len(), dst.stride_u, uv_w, uv_h, label)?;
    validate_slice_plane(dst.v.len(), dst.stride_v, uv_w, uv_h, label)
}

/// Returns whether `libyuv::Android420ToI420Rotate` natively supports non-zero rotation for
/// `(u, v)` (planar I420 or interleaved semi-planar NV12/NV21).
pub(crate) fn supports_fused_android_rotate(u: YuvPlane, v: YuvPlane) -> bool {
    if u.pixel_stride == 1 && v.pixel_stride == 1 {
        return true;
    }
    u.pixel_stride == 2
        && v.pixel_stride == 2
        && u.row_stride == v.row_stride
        && (u.ptr.wrapping_add(1) == v.ptr || v.ptr.wrapping_add(1) == u.ptr)
}

/// Converts cropped Android `YUV_420_888` planes directly into rotated (and optionally vertically
/// flipped) planar I420 in a single pass via `libyuv::Android420ToI420Rotate`.
///
/// For `mode != RotationMode::Rotate0`, `supports_fused_android_rotate(u, v)` must be true.
pub(crate) unsafe fn android420_to_i420_rotate(
    y: YuvPlane,
    u: YuvPlane,
    v: YuvPlane,
    crop: CropRect,
    mode: RotationMode,
    flip_vertical: bool,
    dst: &mut I420PlanesMut<'_>,
) -> Result<(), String> {
    let (exp_w, exp_h) = mode.rotated_dims(crop.width, crop.height);
    if dst.width != exp_w || dst.height != exp_h {
        return Err(format!(
            "Android420ToI420Rotate({mode:?}) expected dst {exp_w}x{exp_h}, got {}x{}",
            dst.width, dst.height
        ));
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
    validate_i420_dst(dst, "Android420ToI420Rotate dst")?;

    let uv_w = crop.width.div_ceil(2);
    let uv_h = crop.height.div_ceil(2);
    let y_off = plane_bounds(y, crop.x, crop.y, crop.width, crop.height, "Y")?;
    let u_off = plane_bounds(u, crop.x / 2, crop.y / 2, uv_w, uv_h, "U")?;
    let v_off = plane_bounds(v, crop.x / 2, crop.y / 2, uv_w, uv_h, "V")?;

    let height_pos = to_c_int(crop.height, "height")?;
    let signed_height = if flip_vertical {
        height_pos
            .checked_neg()
            .ok_or_else(|| format!("libyuv height={height_pos} negation overflow"))?
    } else {
        height_pos
    };

    // SAFETY: Offsets and plane lengths were validated above; caller upholds pointer validity.
    let (src_y, src_u, src_v) = unsafe { (y.ptr.add(y_off), u.ptr.add(u_off), v.ptr.add(v_off)) };
    // SAFETY: Source and rotated destination planes and strides were validated above.
    let rc = unsafe {
        sys::Android420ToI420Rotate(
            src_y,
            to_c_int(y.row_stride, "y_row_stride")?,
            src_u,
            to_c_int(u.row_stride, "u_row_stride")?,
            src_v,
            to_c_int(v.row_stride, "v_row_stride")?,
            to_c_int(u.pixel_stride, "uv_pixel_stride")?,
            dst.y.as_mut_ptr(),
            to_c_int(dst.stride_y, "dst_stride_y")?,
            dst.u.as_mut_ptr(),
            to_c_int(dst.stride_u, "dst_stride_u")?,
            dst.v.as_mut_ptr(),
            to_c_int(dst.stride_v, "dst_stride_v")?,
            to_c_int(crop.width, "width")?,
            signed_height,
            mode.to_sys(),
        )
    };
    if rc != 0 {
        return Err(format!(
            "libyuv::Android420ToI420Rotate({mode:?}) failed (rc={rc})"
        ));
    }
    Ok(())
}

/// Converts cropped Android `YUV_420_888` planes (`Y`, `U`, `V` with planar I420, semi-planar
/// NV12/NV21 including Android's `uv_size - 1` trailing-byte omission, or arbitrary chroma pixel
/// stride) into planar I420.
///
/// # Safety
/// `y.ptr`, `u.ptr`, and `v.ptr` must each point to valid readable memory of at least `len` bytes
/// for the duration of the call, non-overlapping with `dst`. When `u` and `v` describe an
/// interleaved semi-planar buffer (`pixel_stride == 2`, identical `row_stride`, pointers offset
/// by 1 byte), both pointers must lie within the same backing allocation covering every `(U, V)`
/// pair.
pub unsafe fn android420_to_i420(
    y: YuvPlane,
    u: YuvPlane,
    v: YuvPlane,
    crop: CropRect,
    dst: &mut I420PlanesMut<'_>,
) -> Result<(), String> {
    // SAFETY: Caller upholds all source-plane validity and non-overlap preconditions.
    unsafe { android420_to_i420_rotate(y, u, v, crop, RotationMode::Rotate0, false, dst) }
}

/// Copies planar I420 planes using `libyuv::I420Copy`.
pub fn i420_copy(src: &I420Planes<'_>, dst: &mut I420PlanesMut<'_>) -> Result<(), String> {
    if src.width != dst.width || src.height != dst.height {
        return Err(format!(
            "I420Copy size mismatch: src {}x{} != dst {}x{}",
            src.width, src.height, dst.width, dst.height
        ));
    }
    validate_i420_src(src, "I420Copy src")?;
    validate_i420_dst(dst, "I420Copy dst")?;
    // SAFETY: Source and destination slice bounds and strides were verified above.
    let rc = unsafe {
        sys::I420Copy(
            src.y.as_ptr(),
            to_c_int(src.stride_y, "src_stride_y")?,
            src.u.as_ptr(),
            to_c_int(src.stride_u, "src_stride_u")?,
            src.v.as_ptr(),
            to_c_int(src.stride_v, "src_stride_v")?,
            dst.y.as_mut_ptr(),
            to_c_int(dst.stride_y, "dst_stride_y")?,
            dst.u.as_mut_ptr(),
            to_c_int(dst.stride_u, "dst_stride_u")?,
            dst.v.as_mut_ptr(),
            to_c_int(dst.stride_v, "dst_stride_v")?,
            to_c_int(src.width, "width")?,
            to_c_int(src.height, "height")?,
        )
    };
    if rc != 0 {
        return Err(format!("libyuv::I420Copy failed (rc={rc})"));
    }
    Ok(())
}

/// Rotates planar I420 by `mode` clockwise using `libyuv::I420Rotate`.
pub fn i420_rotate(
    src: &I420Planes<'_>,
    dst: &mut I420PlanesMut<'_>,
    mode: RotationMode,
) -> Result<(), String> {
    let (exp_w, exp_h) = mode.rotated_dims(src.width, src.height);
    if dst.width != exp_w || dst.height != exp_h {
        return Err(format!(
            "I420Rotate({mode:?}) expected dst {exp_w}x{exp_h}, got {}x{}",
            dst.width, dst.height
        ));
    }
    validate_i420_src(src, "I420Rotate src")?;
    validate_i420_dst(dst, "I420Rotate dst")?;
    // SAFETY: Source and rotated destination slice bounds and strides were verified above.
    let rc = unsafe {
        sys::I420Rotate(
            src.y.as_ptr(),
            to_c_int(src.stride_y, "src_stride_y")?,
            src.u.as_ptr(),
            to_c_int(src.stride_u, "src_stride_u")?,
            src.v.as_ptr(),
            to_c_int(src.stride_v, "src_stride_v")?,
            dst.y.as_mut_ptr(),
            to_c_int(dst.stride_y, "dst_stride_y")?,
            dst.u.as_mut_ptr(),
            to_c_int(dst.stride_u, "dst_stride_u")?,
            dst.v.as_mut_ptr(),
            to_c_int(dst.stride_v, "dst_stride_v")?,
            to_c_int(src.width, "width")?,
            to_c_int(src.height, "height")?,
            mode.to_sys(),
        )
    };
    if rc != 0 {
        return Err(format!("libyuv::I420Rotate({mode:?}) failed (rc={rc})"));
    }
    Ok(())
}

/// Scales planar I420 using `libyuv::I420Scale`.
pub fn i420_scale(
    src: &I420Planes<'_>,
    dst: &mut I420PlanesMut<'_>,
    filter: ScaleFilter,
) -> Result<(), String> {
    validate_i420_src(src, "I420Scale src")?;
    validate_i420_dst(dst, "I420Scale dst")?;
    // SAFETY: Source and destination slice bounds and strides were verified above.
    let rc = unsafe {
        sys::I420Scale(
            src.y.as_ptr(),
            to_c_int(src.stride_y, "src_stride_y")?,
            src.u.as_ptr(),
            to_c_int(src.stride_u, "src_stride_u")?,
            src.v.as_ptr(),
            to_c_int(src.stride_v, "src_stride_v")?,
            to_c_int(src.width, "src_width")?,
            to_c_int(src.height, "src_height")?,
            dst.y.as_mut_ptr(),
            to_c_int(dst.stride_y, "dst_stride_y")?,
            dst.u.as_mut_ptr(),
            to_c_int(dst.stride_u, "dst_stride_u")?,
            dst.v.as_mut_ptr(),
            to_c_int(dst.stride_v, "dst_stride_v")?,
            to_c_int(dst.width, "dst_width")?,
            to_c_int(dst.height, "dst_height")?,
            filter.to_sys(),
        )
    };
    if rc != 0 {
        return Err(format!("libyuv::I420Scale failed (rc={rc})"));
    }
    Ok(())
}

/// Mirrors planar I420 horizontally using `libyuv::I420Mirror`.
pub fn i420_mirror(src: &I420Planes<'_>, dst: &mut I420PlanesMut<'_>) -> Result<(), String> {
    if src.width != dst.width || src.height != dst.height {
        return Err(format!(
            "I420Mirror size mismatch: src {}x{} != dst {}x{}",
            src.width, src.height, dst.width, dst.height
        ));
    }
    validate_i420_src(src, "I420Mirror src")?;
    validate_i420_dst(dst, "I420Mirror dst")?;
    // SAFETY: Source and destination slice bounds and strides were verified above.
    let rc = unsafe {
        sys::I420Mirror(
            src.y.as_ptr(),
            to_c_int(src.stride_y, "src_stride_y")?,
            src.u.as_ptr(),
            to_c_int(src.stride_u, "src_stride_u")?,
            src.v.as_ptr(),
            to_c_int(src.stride_v, "src_stride_v")?,
            dst.y.as_mut_ptr(),
            to_c_int(dst.stride_y, "dst_stride_y")?,
            dst.u.as_mut_ptr(),
            to_c_int(dst.stride_u, "dst_stride_u")?,
            dst.v.as_mut_ptr(),
            to_c_int(dst.stride_v, "dst_stride_v")?,
            to_c_int(src.width, "width")?,
            to_c_int(src.height, "height")?,
        )
    };
    if rc != 0 {
        return Err(format!("libyuv::I420Mirror failed (rc={rc})"));
    }
    Ok(())
}

/// Mirrors planar I420 horizontally in place using `libyuv::I420Mirror` (`MirrorPlane` explicitly
/// dispatches `MirrorPlaneBytesInPlace` when `src == dst` and strides match).
pub(crate) fn i420_mirror_in_place(buf: &mut I420PlanesMut<'_>) -> Result<(), String> {
    validate_i420_dst(buf, "I420Mirror in-place")?;
    let sy = to_c_int(buf.stride_y, "stride_y")?;
    let su = to_c_int(buf.stride_u, "stride_u")?;
    let sv = to_c_int(buf.stride_v, "stride_v")?;
    let w = to_c_int(buf.width, "width")?;
    let h = to_c_int(buf.height, "height")?;
    let y_ptr = buf.y.as_mut_ptr();
    let u_ptr = buf.u.as_mut_ptr();
    let v_ptr = buf.v.as_mut_ptr();
    // SAFETY: `buf` planes were bounds-checked above; `libyuv::I420Mirror` -> `MirrorPlane`
    // explicitly handles in-place mirroring when `src == dst` with identical strides.
    let rc = unsafe {
        sys::I420Mirror(
            y_ptr, sy, u_ptr, su, v_ptr, sv, y_ptr, sy, u_ptr, su, v_ptr, sv, w, h,
        )
    };
    if rc != 0 {
        return Err(format!("libyuv::I420Mirror(in-place) failed (rc={rc})"));
    }
    Ok(())
}

/// Packs planar I420 into semi-planar NV12 using `libyuv::I420ToNV12`.
pub fn i420_to_nv12(
    src: &I420Planes<'_>,
    dst_y: &mut [u8],
    dst_stride_y: usize,
    dst_uv: &mut [u8],
    dst_stride_uv: usize,
) -> Result<(), String> {
    validate_i420_src(src, "I420ToNV12 src")?;
    let uv_row_bytes = src
        .width
        .div_ceil(2)
        .checked_mul(2)
        .ok_or_else(|| "I420ToNV12 UV row bytes overflow".to_owned())?;
    let uv_h = src.height.div_ceil(2);
    validate_slice_plane(dst_y.len(), dst_stride_y, src.width, src.height, "NV12 Y")?;
    validate_slice_plane(dst_uv.len(), dst_stride_uv, uv_row_bytes, uv_h, "NV12 UV")?;
    // SAFETY: Source and destination slice bounds and strides were verified above.
    let rc = unsafe {
        sys::I420ToNV12(
            src.y.as_ptr(),
            to_c_int(src.stride_y, "src_stride_y")?,
            src.u.as_ptr(),
            to_c_int(src.stride_u, "src_stride_u")?,
            src.v.as_ptr(),
            to_c_int(src.stride_v, "src_stride_v")?,
            dst_y.as_mut_ptr(),
            to_c_int(dst_stride_y, "dst_stride_y")?,
            dst_uv.as_mut_ptr(),
            to_c_int(dst_stride_uv, "dst_stride_uv")?,
            to_c_int(src.width, "width")?,
            to_c_int(src.height, "height")?,
        )
    };
    if rc != 0 {
        return Err(format!("libyuv::I420ToNV12 failed (rc={rc})"));
    }
    Ok(())
}

/// Packs planar I420 into packed YUYV (`YUY2`) using `libyuv::I420ToYUY2`.
pub fn i420_to_yuy2(
    src: &I420Planes<'_>,
    dst_yuy2: &mut [u8],
    dst_stride_yuy2: usize,
) -> Result<(), String> {
    validate_i420_src(src, "I420ToYUY2 src")?;
    let row_bytes = src
        .width
        .div_ceil(2)
        .checked_mul(4)
        .ok_or_else(|| "I420ToYUY2 row bytes overflow".to_owned())?;
    validate_slice_plane(
        dst_yuy2.len(),
        dst_stride_yuy2,
        row_bytes,
        src.height,
        "YUY2 dst",
    )?;
    // SAFETY: Source and destination slice bounds and strides were verified above.
    let rc = unsafe {
        sys::I420ToYUY2(
            src.y.as_ptr(),
            to_c_int(src.stride_y, "src_stride_y")?,
            src.u.as_ptr(),
            to_c_int(src.stride_u, "src_stride_u")?,
            src.v.as_ptr(),
            to_c_int(src.stride_v, "src_stride_v")?,
            dst_yuy2.as_mut_ptr(),
            to_c_int(dst_stride_yuy2, "dst_stride_yuy2")?,
            to_c_int(src.width, "width")?,
            to_c_int(src.height, "height")?,
        )
    };
    if rc != 0 {
        return Err(format!("libyuv::I420ToYUY2 failed (rc={rc})"));
    }
    Ok(())
}
