//! High-level zero-per-frame-allocation Android camera `YUV_420_888` conversion pipeline:
//! fused pre-crop + `Android420ToI420Rotate` + dihedral mirror folding + `I420Scale` + in-place
//! mirror + packed `NV12` / `YU12` / `YUYV`.

mod pipeline;

use crate::i420::{
    I420Planes, I420PlanesMut, RotationMode, ScaleFilter, android420_to_i420_rotate, i420_rotate,
    supports_fused_android_rotate,
};
use crate::{CropRect, YuvPlane, plane_bounds};

use pipeline::{
    borrow_planar_i420_crop, convert_unscaled_aligned, map_crop_to_src, scale_mirror_encode,
};

/// Packed or planar V4L2 camera output pixel format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputPixelFormat {
    /// Semi-planar 4:2:0 (`Y` plane followed by interleaved `UV` plane).
    Nv12,
    /// Planar 4:2:0 (`Y` plane, `U` plane, `V` plane — I420 / YU12).
    Yu12,
    /// Packed 4:2:2 (`Y0 U Y1 V` macropixels, 2 bytes/pixel).
    Yuyv,
}

impl OutputPixelFormat {
    /// Computes the tightly-packed output layout for `(width, height)`, returning `Err` if
    /// dimensions are zero, incompatible (e.g. odd width for `Yuyv`), or overflow `usize`.
    pub fn layout(self, width: usize, height: usize) -> Result<ConvertedFrameLayout, String> {
        if width == 0 || height == 0 {
            return Err(format!("invalid empty output dimensions {width}x{height}"));
        }
        match self {
            Self::Nv12 => {
                let y_size = width
                    .checked_mul(height)
                    .ok_or_else(|| "NV12 Y plane size overflow".to_owned())?;
                let stride_uv = width
                    .div_ceil(2)
                    .checked_mul(2)
                    .ok_or_else(|| "NV12 UV stride overflow".to_owned())?;
                let uv_size = stride_uv
                    .checked_mul(height.div_ceil(2))
                    .ok_or_else(|| "NV12 UV plane size overflow".to_owned())?;
                let bytes_written = y_size
                    .checked_add(uv_size)
                    .ok_or_else(|| "NV12 total buffer size overflow".to_owned())?;
                Ok(ConvertedFrameLayout {
                    bytes_written,
                    stride_y: width,
                    stride_uv,
                    uv_offset: y_size,
                })
            }
            Self::Yu12 => {
                let y_size = width
                    .checked_mul(height)
                    .ok_or_else(|| "YU12 Y plane size overflow".to_owned())?;
                let stride_uv = width.div_ceil(2);
                let chroma_plane = stride_uv
                    .checked_mul(height.div_ceil(2))
                    .ok_or_else(|| "YU12 chroma plane size overflow".to_owned())?;
                let bytes_written = y_size
                    .checked_add(chroma_plane)
                    .and_then(|v| v.checked_add(chroma_plane))
                    .ok_or_else(|| "YU12 total buffer size overflow".to_owned())?;
                Ok(ConvertedFrameLayout {
                    bytes_written,
                    stride_y: width,
                    stride_uv,
                    uv_offset: y_size,
                })
            }
            Self::Yuyv => {
                if !width.is_multiple_of(2) {
                    return Err(format!(
                        "YUYV output requires even width, got {width}x{height}"
                    ));
                }
                let stride_y = width
                    .checked_mul(2)
                    .ok_or_else(|| "YUYV row stride overflow".to_owned())?;
                let bytes_written = stride_y
                    .checked_mul(height)
                    .ok_or_else(|| "YUYV total buffer size overflow".to_owned())?;
                Ok(ConvertedFrameLayout {
                    bytes_written,
                    stride_y,
                    stride_uv: 0,
                    uv_offset: 0,
                })
            }
        }
    }
}

/// Output plane layout metadata returned by [`convert_android_yuv420_to_output`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConvertedFrameLayout {
    pub bytes_written: usize,
    pub stride_y: usize,
    pub stride_uv: usize,
    pub uv_offset: usize,
}

/// Configuration for [`convert_android_yuv420_to_output`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CameraConvertConfig {
    pub src_width: usize,
    pub src_height: usize,
    pub dst_width: usize,
    pub dst_height: usize,
    pub rotation: RotationMode,
    pub mirror_horizontal: bool,
    pub output_format: OutputPixelFormat,
    pub filter: ScaleFilter,
}

/// Computes an aspect-preserving, 4:2:0-even-aligned center-crop rectangle within
/// `(src_w, src_h)` matching the aspect ratio of `(dst_w, dst_h)`.
pub fn compute_center_crop(src_w: usize, src_h: usize, dst_w: usize, dst_h: usize) -> CropRect {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return CropRect {
            x: 0,
            y: 0,
            width: src_w,
            height: src_h,
        };
    }
    let lhs = (src_w as u128) * (dst_h as u128);
    let rhs = (dst_w as u128) * (src_h as u128);
    match lhs.cmp(&rhs) {
        std::cmp::Ordering::Greater => {
            let raw_w = (((src_h as u128) * (dst_w as u128)) / (dst_h as u128)) as usize;
            let width = if src_w >= 2 {
                (raw_w & !1).clamp(2, src_w)
            } else {
                src_w
            };
            let x = ((src_w - width) / 2) & !1;
            CropRect {
                x,
                y: 0,
                width,
                height: src_h,
            }
        }
        std::cmp::Ordering::Less => {
            let raw_h = (((src_w as u128) * (dst_h as u128)) / (dst_w as u128)) as usize;
            let height = if src_h >= 2 {
                (raw_h & !1).clamp(2, src_h)
            } else {
                src_h
            };
            let y = ((src_h - height) / 2) & !1;
            CropRect {
                x: 0,
                y,
                width: src_w,
                height,
            }
        }
        std::cmp::Ordering::Equal => CropRect {
            x: 0,
            y: 0,
            width: src_w,
            height: src_h,
        },
    }
}

#[derive(Default)]
pub(super) struct I420ScratchBuf {
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
    width: usize,
    height: usize,
}

impl I420ScratchBuf {
    pub(super) fn prepare(
        &mut self,
        width: usize,
        height: usize,
    ) -> Result<I420PlanesMut<'_>, String> {
        let uv_w = width.div_ceil(2);
        let uv_h = height.div_ceil(2);
        let y_len = width
            .checked_mul(height)
            .ok_or_else(|| "I420 scratch Y size overflow".to_owned())?;
        let uv_len = uv_w
            .checked_mul(uv_h)
            .ok_or_else(|| "I420 scratch UV size overflow".to_owned())?;
        if self.y.len() < y_len {
            self.y.resize(y_len, 0);
        }
        if self.u.len() < uv_len {
            self.u.resize(uv_len, 0);
        }
        if self.v.len() < uv_len {
            self.v.resize(uv_len, 0);
        }
        self.width = width;
        self.height = height;
        Ok(I420PlanesMut {
            y: &mut self.y[..y_len],
            stride_y: width,
            u: &mut self.u[..uv_len],
            stride_u: uv_w,
            v: &mut self.v[..uv_len],
            stride_v: uv_w,
            width,
            height,
        })
    }

    pub(super) fn as_cropped(&self, crop: CropRect) -> I420Planes<'_> {
        let stride_y = self.width;
        let stride_uv = self.width.div_ceil(2);
        let y_off = crop.y * stride_y + crop.x;
        let uv_off = (crop.y / 2) * stride_uv + (crop.x / 2);
        I420Planes {
            y: &self.y[y_off..],
            stride_y,
            u: &self.u[uv_off..],
            stride_u: stride_uv,
            v: &self.v[uv_off..],
            stride_v: stride_uv,
            width: crop.width,
            height: crop.height,
        }
    }

    pub(super) fn as_full(&self) -> I420Planes<'_> {
        self.as_cropped(CropRect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        })
    }

    pub(super) fn as_full_mut(&mut self) -> I420PlanesMut<'_> {
        let uv_w = self.width.div_ceil(2);
        let y_len = self.width * self.height;
        let uv_len = uv_w * self.height.div_ceil(2);
        I420PlanesMut {
            y: &mut self.y[..y_len],
            stride_y: self.width,
            u: &mut self.u[..uv_len],
            stride_u: uv_w,
            v: &mut self.v[..uv_len],
            stride_v: uv_w,
            width: self.width,
            height: self.height,
        }
    }
}

/// Reusable intermediate I420 scratch buffers for zero-per-frame-allocation camera conversion.
/// Buffers grow lazily on the first frame (or resolution change) and are reused across frames;
/// direct 1-pass paths leave both buffers unallocated.
#[derive(Default)]
pub struct CameraConvertScratch {
    pub(super) primary: I420ScratchBuf,
    pub(super) secondary: I420ScratchBuf,
}

impl CameraConvertScratch {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub(crate) fn capacities(&self) -> [usize; 2] {
        [self.primary.y.capacity(), self.secondary.y.capacity()]
    }
}

fn validate_full_source_planes(
    y: YuvPlane,
    u: YuvPlane,
    v: YuvPlane,
    src_width: usize,
    src_height: usize,
) -> Result<(), String> {
    if y.pixel_stride != 1 {
        return Err(format!("unsupported Y pixel stride {}", y.pixel_stride));
    }
    if u.pixel_stride == 0 || u.pixel_stride != v.pixel_stride {
        return Err(format!(
            "mismatched UV pixel strides u={} v={}",
            u.pixel_stride, v.pixel_stride
        ));
    }
    let uv_w = src_width.div_ceil(2);
    let uv_h = src_height.div_ceil(2);
    let _ = plane_bounds(y, 0, 0, src_width, src_height, "Y")?;
    let _ = plane_bounds(u, 0, 0, uv_w, uv_h, "U")?;
    let _ = plane_bounds(v, 0, 0, uv_w, uv_h, "V")?;
    Ok(())
}

pub(super) unsafe fn android420_rotate_into_primary(
    y: YuvPlane,
    u: YuvPlane,
    v: YuvPlane,
    src_crop: CropRect,
    rot: RotationMode,
    flip_v: bool,
    scratch: &mut CameraConvertScratch,
) -> Result<(), String> {
    let (out_w, out_h) = rot.rotated_dims(src_crop.width, src_crop.height);
    if rot == RotationMode::Rotate0 || supports_fused_android_rotate(u, v) {
        let mut dst_i420 = scratch.primary.prepare(out_w, out_h)?;
        // SAFETY: Caller upholds source-plane validity; `primary` is disjoint from input.
        return unsafe { android420_to_i420_rotate(y, u, v, src_crop, rot, flip_v, &mut dst_i420) };
    }
    let mut unpacked = scratch.secondary.prepare(src_crop.width, src_crop.height)?;
    // SAFETY: Caller upholds source-plane validity; `secondary` is disjoint from input.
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
    let mut rotated = scratch.primary.prepare(out_w, out_h)?;
    i420_rotate(&scratch.secondary.as_full(), &mut rotated, rot)
}

/// Converts an Android camera `YUV_420_888` frame through rotation -> aspect-preserving center
/// crop -> `I420Scale` -> optional horizontal mirror -> final `NV12` / `YU12` / `YUYV` directly
/// into `dst`, reusing `scratch` with zero per-frame heap allocations after warmup.
///
/// Handles Android semi-planar UV buffers whose reported length omits the final trailing byte
/// (`len == (uv_h - 1) * uv_row_stride + (uv_w - 1) * uv_pixel_stride + 1`, i.e. `uv_size - 1`).
///
/// # Safety
/// `y.ptr`, `u.ptr`, and `v.ptr` must uphold the same validity and backing-allocation invariants
/// as [`crate::android420_to_i420`], and must not overlap `dst`.
pub unsafe fn convert_android_yuv420_to_output(
    y: YuvPlane,
    u: YuvPlane,
    v: YuvPlane,
    config: CameraConvertConfig,
    scratch: &mut CameraConvertScratch,
    dst: &mut [u8],
) -> Result<ConvertedFrameLayout, String> {
    if config.src_width == 0 || config.src_height == 0 {
        return Err(format!(
            "invalid empty camera source {}x{}",
            config.src_width, config.src_height
        ));
    }
    let layout = config
        .output_format
        .layout(config.dst_width, config.dst_height)?;
    if dst.len() < layout.bytes_written {
        return Err(format!(
            "camera output buffer too small: {} < {}",
            dst.len(),
            layout.bytes_written
        ));
    }
    validate_full_source_planes(y, u, v, config.src_width, config.src_height)?;

    let (rot_w, rot_h) = config
        .rotation
        .rotated_dims(config.src_width, config.src_height);
    let rot_crop = compute_center_crop(rot_w, rot_h, config.dst_width, config.dst_height);
    let needs_scale = rot_crop.width != config.dst_width || rot_crop.height != config.dst_height;
    let pre_crop = map_crop_to_src(
        rot_crop,
        config.src_width,
        config.src_height,
        config.rotation,
    );

    if !needs_scale && let Some(src_crop) = pre_crop {
        // SAFETY: Source planes were validated above and are disjoint from `scratch` and `dst`.
        unsafe {
            convert_unscaled_aligned(y, u, v, src_crop, config, layout, scratch, dst)?;
        }
        return Ok(layout);
    }

    // Direct zero-copy planar I420 borrow on `Rotate0` skips unpacking entirely.
    if config.rotation == RotationMode::Rotate0 {
        // SAFETY: Source planes were validated above and stay live for `scale_mirror_encode`.
        if let Some(src_i420) = unsafe { borrow_planar_i420_crop(y, u, v, rot_crop)? } {
            scale_mirror_encode(
                &src_i420,
                needs_scale,
                config,
                layout,
                &mut scratch.secondary,
                dst,
            )?;
            return Ok(layout);
        }
    }

    let (src_crop, crop_in_primary) = match pre_crop {
        Some(sc) => (
            sc,
            CropRect {
                x: 0,
                y: 0,
                width: rot_crop.width,
                height: rot_crop.height,
            },
        ),
        None => (
            CropRect {
                x: 0,
                y: 0,
                width: config.src_width,
                height: config.src_height,
            },
            rot_crop,
        ),
    };
    // SAFETY: Source planes were validated above and are disjoint from `scratch`.
    unsafe {
        android420_rotate_into_primary(y, u, v, src_crop, config.rotation, false, scratch)?;
    }
    let cropped_view = scratch.primary.as_cropped(crop_in_primary);
    scale_mirror_encode(
        &cropped_view,
        needs_scale,
        config,
        layout,
        &mut scratch.secondary,
        dst,
    )?;
    Ok(layout)
}
