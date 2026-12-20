//! High-level zero-per-frame-allocation Android camera `YUV_420_888` conversion pipeline:
//! Android420 -> rotation -> aspect-preserving center crop -> `I420Scale` -> optional horizontal
//! mirror -> packed `NV12` / `YU12` / `YUYV`.

use crate::i420::{
    I420Planes, I420PlanesMut, RotationMode, ScaleFilter, android420_to_i420, i420_copy,
    i420_mirror, i420_rotate, i420_scale, i420_to_nv12, i420_to_yuy2,
};
use crate::{CropRect, YuvPlane};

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
struct I420ScratchBuf {
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
    width: usize,
    height: usize,
}

impl I420ScratchBuf {
    fn prepare(&mut self, width: usize, height: usize) -> Result<I420PlanesMut<'_>, String> {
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

    fn as_cropped(&self, crop: CropRect) -> I420Planes<'_> {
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

    fn as_full(&self) -> I420Planes<'_> {
        self.as_cropped(CropRect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        })
    }
}

/// Reusable intermediate I420 scratch buffers for zero-per-frame-allocation camera conversion.
/// Buffers grow lazily on the first frame (or resolution change) and are reused across frames.
#[derive(Default)]
pub struct CameraConvertScratch {
    unpacked: I420ScratchBuf,
    rotated: I420ScratchBuf,
    scaled: I420ScratchBuf,
    mirrored: I420ScratchBuf,
}

impl CameraConvertScratch {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub(crate) fn capacities(&self) -> [usize; 4] {
        [
            self.unpacked.y.capacity(),
            self.rotated.y.capacity(),
            self.scaled.y.capacity(),
            self.mirrored.y.capacity(),
        ]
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
            let chroma_len = layout.stride_uv * src.height.div_ceil(2);
            let (dst_y, rest) = dst[..layout.bytes_written].split_at_mut(layout.uv_offset);
            let (dst_u, dst_v) = rest.split_at_mut(chroma_len);
            let mut out = I420PlanesMut {
                y: dst_y,
                stride_y: layout.stride_y,
                u: dst_u,
                stride_u: layout.stride_uv,
                v: dst_v,
                stride_v: layout.stride_uv,
                width: src.width,
                height: src.height,
            };
            i420_copy(src, &mut out)
        }
        OutputPixelFormat::Yuyv => {
            i420_to_yuy2(src, &mut dst[..layout.bytes_written], layout.stride_y)
        }
    }
}

fn mirror_and_encode(
    src: &I420Planes<'_>,
    config: CameraConvertConfig,
    layout: ConvertedFrameLayout,
    mirrored: &mut I420ScratchBuf,
    dst: &mut [u8],
) -> Result<(), String> {
    if !config.mirror_horizontal {
        return encode_i420_output(src, config.output_format, layout, dst);
    }
    if config.output_format == OutputPixelFormat::Yu12 {
        let chroma_len = layout.stride_uv * config.dst_height.div_ceil(2);
        let (dst_y, rest) = dst[..layout.bytes_written].split_at_mut(layout.uv_offset);
        let (dst_u, dst_v) = rest.split_at_mut(chroma_len);
        let mut out = I420PlanesMut {
            y: dst_y,
            stride_y: layout.stride_y,
            u: dst_u,
            stride_u: layout.stride_uv,
            v: dst_v,
            stride_v: layout.stride_uv,
            width: config.dst_width,
            height: config.dst_height,
        };
        return i420_mirror(src, &mut out);
    }
    let mut mirror_dst = mirrored.prepare(config.dst_width, config.dst_height)?;
    i420_mirror(src, &mut mirror_dst)?;
    encode_i420_output(&mirrored.as_full(), config.output_format, layout, dst)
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
/// as [`android420_to_i420`], and must not overlap `dst`.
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

    let src_crop = CropRect {
        x: 0,
        y: 0,
        width: config.src_width,
        height: config.src_height,
    };
    let mut unpacked_dst = scratch
        .unpacked
        .prepare(config.src_width, config.src_height)?;
    // SAFETY: Caller upholds source plane validity; `unpacked_dst` is disjoint from input planes.
    unsafe { android420_to_i420(y, u, v, src_crop, &mut unpacked_dst)? };

    let (rot_w, rot_h) = config
        .rotation
        .rotated_dims(config.src_width, config.src_height);
    let rotated_ref = if config.rotation == RotationMode::Rotate0 {
        &scratch.unpacked
    } else {
        let mut rot_dst = scratch.rotated.prepare(rot_w, rot_h)?;
        i420_rotate(&scratch.unpacked.as_full(), &mut rot_dst, config.rotation)?;
        &scratch.rotated
    };

    let crop = compute_center_crop(rot_w, rot_h, config.dst_width, config.dst_height);
    let cropped = rotated_ref.as_cropped(crop);
    let scaled_view = if crop.width == config.dst_width && crop.height == config.dst_height {
        cropped
    } else {
        let mut scaled_dst = scratch
            .scaled
            .prepare(config.dst_width, config.dst_height)?;
        i420_scale(&cropped, &mut scaled_dst, config.filter)?;
        scratch.scaled.as_full()
    };

    mirror_and_encode(&scaled_view, config, layout, &mut scratch.mirrored, dst)?;
    Ok(layout)
}
