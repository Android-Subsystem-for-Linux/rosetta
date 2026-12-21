//! Fused camera conversion pipeline stages: pre-rotation crop mapping, dihedral mirror folding,
//! direct 1-pass unscaled fast paths, and in-place mirrored scaling/encoding.

use crate::i420::{
    I420Planes, I420PlanesMut, RotationMode, android420_to_i420_rotate, i420_copy, i420_mirror,
    i420_mirror_in_place, i420_rotate, i420_scale, i420_to_nv12, i420_to_yuy2,
    supports_fused_android_rotate,
};
use crate::nv12::{android420_to_nv12_ptr_inner, nv12_mirror_cropped};
use crate::{CropRect, YuvPlane, plane_bounds};

use super::{
    CameraConvertConfig, CameraConvertScratch, ConvertedFrameLayout, I420ScratchBuf,
    OutputPixelFormat, android420_rotate_into_primary,
};

fn yu12_dst_planes(
    dst: &mut [u8],
    width: usize,
    height: usize,
    layout: ConvertedFrameLayout,
) -> I420PlanesMut<'_> {
    let chroma_len = layout.stride_uv * height.div_ceil(2);
    let (dst_y, rest) = dst[..layout.bytes_written].split_at_mut(layout.uv_offset);
    let (dst_u, dst_v) = rest.split_at_mut(chroma_len);
    I420PlanesMut {
        y: dst_y,
        stride_y: layout.stride_y,
        u: dst_u,
        stride_u: layout.stride_uv,
        v: dst_v,
        stride_v: layout.stride_uv,
        width,
        height,
    }
}

fn encode_i420_output(
    src: &I420Planes<'_>,
    format: OutputPixelFormat,
    layout: ConvertedFrameLayout,
    dst: &mut [u8],
) -> Result<(), String> {
    match format {
        OutputPixelFormat::Nv12 => {
            let (dst_y, dst_uv) = dst[..layout.bytes_written].split_at_mut(layout.uv_offset);
            i420_to_nv12(src, dst_y, layout.stride_y, dst_uv, layout.stride_uv)
        }
        OutputPixelFormat::Yu12 => {
            let mut out = yu12_dst_planes(dst, src.width, src.height, layout);
            i420_copy(src, &mut out)
        }
        OutputPixelFormat::Yuyv => {
            i420_to_yuy2(src, &mut dst[..layout.bytes_written], layout.stride_y)
        }
    }
}

/// Maps a crop rectangle in rotated coordinates (`rot_w x rot_h`) back into source coordinates
/// (`src_w x src_h`) when 4:2:0 chroma subsampling stays identical to rotate-full-then-crop.
pub(super) fn map_crop_to_src(
    rot_crop: CropRect,
    src_w: usize,
    src_h: usize,
    rot: RotationMode,
) -> Option<CropRect> {
    let (rx, ry, rw, rh) = (rot_crop.x, rot_crop.y, rot_crop.width, rot_crop.height);
    let (sx, sy, sw, sh) = match rot {
        RotationMode::Rotate0 => (rx, ry, rw, rh),
        RotationMode::Rotate90 => (ry, src_h.checked_sub(rx + rw)?, rh, rw),
        RotationMode::Rotate180 => (
            src_w.checked_sub(rx + rw)?,
            src_h.checked_sub(ry + rh)?,
            rw,
            rh,
        ),
        RotationMode::Rotate270 => (src_w.checked_sub(ry + rh)?, rx, rh, rw),
    };
    if !sx.is_multiple_of(2) || !sy.is_multiple_of(2) {
        return None;
    }
    if (!sw.is_multiple_of(2) && !(sx == 0 && sw == src_w))
        || (!sh.is_multiple_of(2) && !(sy == 0 && sh == src_h))
    {
        return None;
    }
    Some(CropRect {
        x: sx,
        y: sy,
        width: sw,
        height: sh,
    })
}

/// Folds `mirror_horizontal(Rotate(x))` via the dihedral `D_4` identities when no rescaling sits
/// between rotation and mirror:
/// - `mirror_h(Rotate90(x))  == Rotate90(vflip(x))`
/// - `mirror_h(Rotate180(x)) == Rotate0(vflip(x))`
/// - `mirror_h(Rotate270(x)) == Rotate270(vflip(x))`
fn fold_rotate_mirror(rot: RotationMode, mirror_h: bool) -> (RotationMode, bool, bool) {
    if !mirror_h {
        return (rot, false, false);
    }
    match rot {
        RotationMode::Rotate0 => (RotationMode::Rotate0, false, true),
        RotationMode::Rotate90 => (RotationMode::Rotate90, true, false),
        RotationMode::Rotate180 => (RotationMode::Rotate0, true, false),
        RotationMode::Rotate270 => (RotationMode::Rotate270, true, false),
    }
}

fn is_interleaved_nv12(u: YuvPlane, v: YuvPlane) -> bool {
    u.pixel_stride == 2
        && v.pixel_stride == 2
        && u.row_stride == v.row_stride
        && u.ptr.wrapping_add(1) == v.ptr
}

/// Borrows planar I420 source planes (`pixel_stride == 1`) at `crop` with zero copies.
pub(super) unsafe fn borrow_planar_i420_crop<'a>(
    y: YuvPlane,
    u: YuvPlane,
    v: YuvPlane,
    crop: CropRect,
) -> Result<Option<I420Planes<'a>>, String> {
    let uv_w = crop.width.div_ceil(2);
    let uv_h = crop.height.div_ceil(2);
    if u.pixel_stride != 1
        || v.pixel_stride != 1
        || y.row_stride < crop.width
        || u.row_stride < uv_w
        || v.row_stride < uv_w
    {
        return Ok(None);
    }
    let y_off = plane_bounds(y, crop.x, crop.y, crop.width, crop.height, "Y")?;
    let u_off = plane_bounds(u, crop.x / 2, crop.y / 2, uv_w, uv_h, "U")?;
    let v_off = plane_bounds(v, crop.x / 2, crop.y / 2, uv_w, uv_h, "V")?;
    // SAFETY: Offsets were checked strictly inside each plane's `len`; caller guarantees backing
    // buffers remain readable for `'a`.
    unsafe {
        Ok(Some(I420Planes {
            y: std::slice::from_raw_parts(y.ptr.add(y_off), y.len - y_off),
            stride_y: y.row_stride,
            u: std::slice::from_raw_parts(u.ptr.add(u_off), u.len - u_off),
            stride_u: u.row_stride,
            v: std::slice::from_raw_parts(v.ptr.add(v_off), v.len - v_off),
            stride_v: v.row_stride,
            width: crop.width,
            height: crop.height,
        }))
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal NV12 unscaled dispatch stage"
)]
unsafe fn convert_unscaled_nv12(
    y: YuvPlane,
    u: YuvPlane,
    v: YuvPlane,
    src_crop: CropRect,
    eff_rot: RotationMode,
    flip_v: bool,
    post_mirror_h: bool,
    layout: ConvertedFrameLayout,
    scratch: &mut CameraConvertScratch,
    dst: &mut [u8],
) -> Result<(), String> {
    if eff_rot == RotationMode::Rotate0 && !post_mirror_h {
        // SAFETY: Source planes verified by caller and disjoint from `dst`.
        return unsafe {
            android420_to_nv12_ptr_inner(
                y,
                u,
                v,
                src_crop,
                flip_v,
                dst.as_mut_ptr(),
                layout.bytes_written,
            )
        };
    }
    if eff_rot == RotationMode::Rotate0 && post_mirror_h && is_interleaved_nv12(u, v) {
        // SAFETY: `is_interleaved_nv12` verified NV12 layout; buffers disjoint from `dst`.
        return unsafe { nv12_mirror_cropped(y, u, v, src_crop, dst) };
    }
    // SAFETY: Source planes verified by caller and disjoint from `scratch`.
    unsafe {
        android420_rotate_into_primary(y, u, v, src_crop, eff_rot, flip_v, scratch)?;
    }
    if post_mirror_h {
        i420_mirror_in_place(&mut scratch.primary.as_full_mut())?;
    }
    encode_i420_output(
        &scratch.primary.as_full(),
        OutputPixelFormat::Nv12,
        layout,
        dst,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal YU12 unscaled dispatch stage"
)]
unsafe fn convert_unscaled_yu12(
    y: YuvPlane,
    u: YuvPlane,
    v: YuvPlane,
    src_crop: CropRect,
    eff_rot: RotationMode,
    flip_v: bool,
    post_mirror_h: bool,
    config: CameraConvertConfig,
    layout: ConvertedFrameLayout,
    scratch: &mut CameraConvertScratch,
    dst: &mut [u8],
) -> Result<(), String> {
    if !post_mirror_h && (eff_rot == RotationMode::Rotate0 || supports_fused_android_rotate(u, v)) {
        let mut out = yu12_dst_planes(dst, config.dst_width, config.dst_height, layout);
        // SAFETY: Source planes verified by caller and disjoint from `dst`.
        return unsafe { android420_to_i420_rotate(y, u, v, src_crop, eff_rot, flip_v, &mut out) };
    }
    if eff_rot == RotationMode::Rotate0 && post_mirror_h {
        // SAFETY: Source planes stay live for the duration of `i420_mirror`.
        if let Some(src_i420) = unsafe { borrow_planar_i420_crop(y, u, v, src_crop)? } {
            let mut out = yu12_dst_planes(dst, config.dst_width, config.dst_height, layout);
            return i420_mirror(&src_i420, &mut out);
        }
        // SAFETY: Source planes verified by caller and disjoint from `scratch`.
        unsafe {
            android420_rotate_into_primary(
                y,
                u,
                v,
                src_crop,
                RotationMode::Rotate0,
                false,
                scratch,
            )?;
        }
        let mut out = yu12_dst_planes(dst, config.dst_width, config.dst_height, layout);
        return i420_mirror(&scratch.primary.as_full(), &mut out);
    }
    // Exotic `pixel_stride >= 3` with non-zero rotation: unpack into `primary`, rotate into `dst`.
    let mut unpacked = scratch.primary.prepare(src_crop.width, src_crop.height)?;
    // SAFETY: Source planes verified by caller and disjoint from `primary`.
    unsafe {
        android420_to_i420_rotate(
            y,
            u,
            v,
            src_crop,
            RotationMode::Rotate0,
            flip_v,
            &mut unpacked,
        )?;
    }
    let mut out = yu12_dst_planes(dst, config.dst_width, config.dst_height, layout);
    i420_rotate(&scratch.primary.as_full(), &mut out, eff_rot)
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal YUYV unscaled dispatch stage"
)]
unsafe fn convert_unscaled_yuyv(
    y: YuvPlane,
    u: YuvPlane,
    v: YuvPlane,
    src_crop: CropRect,
    eff_rot: RotationMode,
    flip_v: bool,
    post_mirror_h: bool,
    layout: ConvertedFrameLayout,
    scratch: &mut CameraConvertScratch,
    dst: &mut [u8],
) -> Result<(), String> {
    if eff_rot == RotationMode::Rotate0 && !post_mirror_h && !flip_v {
        // SAFETY: Source planes stay live for the duration of `i420_to_yuy2`.
        if let Some(src_i420) = unsafe { borrow_planar_i420_crop(y, u, v, src_crop)? } {
            return i420_to_yuy2(&src_i420, &mut dst[..layout.bytes_written], layout.stride_y);
        }
    }
    // SAFETY: Source planes verified by caller and disjoint from `scratch`.
    unsafe {
        android420_rotate_into_primary(y, u, v, src_crop, eff_rot, flip_v, scratch)?;
    }
    if post_mirror_h {
        i420_mirror_in_place(&mut scratch.primary.as_full_mut())?;
    }
    encode_i420_output(
        &scratch.primary.as_full(),
        OutputPixelFormat::Yuyv,
        layout,
        dst,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "direct no-scale pipeline dispatch across formats and transforms"
)]
pub(super) unsafe fn convert_unscaled_aligned(
    y: YuvPlane,
    u: YuvPlane,
    v: YuvPlane,
    src_crop: CropRect,
    config: CameraConvertConfig,
    layout: ConvertedFrameLayout,
    scratch: &mut CameraConvertScratch,
    dst: &mut [u8],
) -> Result<(), String> {
    let (eff_rot, flip_v, post_mirror_h) =
        fold_rotate_mirror(config.rotation, config.mirror_horizontal);
    match config.output_format {
        OutputPixelFormat::Nv12 => unsafe {
            // SAFETY: Caller upholds all source-plane and destination invariants.
            convert_unscaled_nv12(
                y,
                u,
                v,
                src_crop,
                eff_rot,
                flip_v,
                post_mirror_h,
                layout,
                scratch,
                dst,
            )
        },
        OutputPixelFormat::Yu12 => unsafe {
            // SAFETY: Caller upholds all source-plane and destination invariants.
            convert_unscaled_yu12(
                y,
                u,
                v,
                src_crop,
                eff_rot,
                flip_v,
                post_mirror_h,
                config,
                layout,
                scratch,
                dst,
            )
        },
        OutputPixelFormat::Yuyv => unsafe {
            // SAFETY: Caller upholds all source-plane and destination invariants.
            convert_unscaled_yuyv(
                y,
                u,
                v,
                src_crop,
                eff_rot,
                flip_v,
                post_mirror_h,
                layout,
                scratch,
                dst,
            )
        },
    }
}

pub(super) fn scale_mirror_encode(
    cropped: &I420Planes<'_>,
    needs_scale: bool,
    config: CameraConvertConfig,
    layout: ConvertedFrameLayout,
    secondary: &mut I420ScratchBuf,
    dst: &mut [u8],
) -> Result<(), String> {
    if !needs_scale {
        if !config.mirror_horizontal {
            return encode_i420_output(cropped, config.output_format, layout, dst);
        }
        if config.output_format == OutputPixelFormat::Yu12 {
            let mut out = yu12_dst_planes(dst, config.dst_width, config.dst_height, layout);
            return i420_mirror(cropped, &mut out);
        }
        let mut mirrored = secondary.prepare(config.dst_width, config.dst_height)?;
        i420_mirror(cropped, &mut mirrored)?;
        return encode_i420_output(&secondary.as_full(), config.output_format, layout, dst);
    }

    if config.output_format == OutputPixelFormat::Yu12 && !config.mirror_horizontal {
        let mut out = yu12_dst_planes(dst, config.dst_width, config.dst_height, layout);
        return i420_scale(cropped, &mut out, config.filter);
    }

    let mut scaled_dst = secondary.prepare(config.dst_width, config.dst_height)?;
    i420_scale(cropped, &mut scaled_dst, config.filter)?;

    if !config.mirror_horizontal {
        return encode_i420_output(&secondary.as_full(), config.output_format, layout, dst);
    }
    if config.output_format == OutputPixelFormat::Yu12 {
        let mut out = yu12_dst_planes(dst, config.dst_width, config.dst_height, layout);
        return i420_mirror(&secondary.as_full(), &mut out);
    }
    i420_mirror_in_place(&mut secondary.as_full_mut())?;
    encode_i420_output(&secondary.as_full(), config.output_format, layout, dst)
}
