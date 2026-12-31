//! CPU-backed (`memfd` / dma-buf) NV12 and 32bpp RGBA/BGRA frame upload helpers for the
//! per-encoder GLES3 worker thread.

use std::os::fd::{AsFd, OwnedFd};

use asl_media::egl_blitter::{BlitTransform, ColorMatrix, CpuNv12Frame, CpuRgbaFrame, EglBlitter};
use asl_media::mmap::RawMmap;
use asl_ndk_compat::egl::EglSurface;
use log::warn;
use rustix::mm::ProtFlags;

use crate::encoder::format::{map_cpu_rgba_format, resolve_cpu_slice_range};
use crate::protocol::PIXFMT_NV12;

/// Pre-registered read-only `V4L2_MEMORY_MMAP` encoder input slot.
pub struct RegisteredOutputSlot {
    pub mmap: RawMmap,
}

/// Geometry and pixel format of a CPU-backed encoder input buffer.
#[derive(Clone, Copy, Debug)]
pub struct CpuFrameLayout {
    pub pixfmt: u32,
    pub stride_y: u32,
    pub stride_uv: u32,
    pub uv_offset: u32,
}

/// Borrowed GLES3 target surface state owned by the encoder GL worker thread.
pub struct CpuBlitTarget<'a> {
    pub encoder_id: u64,
    pub blitter: &'a mut EglBlitter,
    pub surface: EglSurface,
    pub width: u32,
    pub height: u32,
    pub color_matrix: ColorMatrix,
}

/// Maps a transient sealed `memfd` and blits `[data_offset .. data_offset + length)` into the
/// encoder input `EGLSurface`.
pub fn blit_transient_memfd(
    target: &mut CpuBlitTarget<'_>,
    fd: &OwnedFd,
    data_offset: u32,
    length: u32,
    layout: CpuFrameLayout,
    pts_ns: i64,
) -> i32 {
    let Some(map_len) = (data_offset as usize)
        .checked_add(length as usize)
        .filter(|&n| n > 0)
    else {
        warn!(
            "encoder {}: invalid transient input range offset={data_offset} len={length}",
            target.encoder_id
        );
        return -libc::EINVAL;
    };
    // SAFETY: `map_sealed_memfd` validates seals and size; V4L2/dma-buf slot is exclusively
    // queued to the host while this call executes.
    let map = match unsafe { RawMmap::map_sealed_memfd(fd.as_fd(), map_len, ProtFlags::READ) } {
        Ok(m) => m,
        Err(err) => {
            warn!(
                "encoder {}: map transient input memfd failed: {err}",
                target.encoder_id
            );
            return -libc::EINVAL;
        }
    };
    let range = match resolve_cpu_slice_range(map.len(), data_offset, length) {
        Ok(r) => r,
        Err(errno) => return errno,
    };
    blit_cpu_bytes(target, &map.as_slice()[range], layout, pts_ns)
}

/// Uploads NV12 or 32bpp RGBA/BGRA CPU bytes into the encoder input `EGLSurface`.
pub fn blit_cpu_bytes(
    target: &mut CpuBlitTarget<'_>,
    bytes: &[u8],
    layout: CpuFrameLayout,
    pts_ns: i64,
) -> i32 {
    let res = if layout.pixfmt == PIXFMT_NV12 {
        blit_nv12_bytes(target, bytes, layout, pts_ns)
    } else if let Some(rgba_fmt) = map_cpu_rgba_format(layout.pixfmt) {
        blit_rgba_bytes(target, bytes, layout.stride_y, rgba_fmt, pts_ns)
    } else {
        Err(format!("unsupported encoder CPU pixfmt {}", layout.pixfmt))
    };

    if let Err(err) = res {
        warn!("encoder {}: CPU blit failed: {err}", target.encoder_id);
        return -libc::EIO;
    }
    0
}

fn blit_nv12_bytes(
    target: &mut CpuBlitTarget<'_>,
    bytes: &[u8],
    layout: CpuFrameLayout,
    pts_ns: i64,
) -> Result<(), String> {
    let stride_y = if layout.stride_y > 0 {
        layout.stride_y as usize
    } else {
        target.width as usize
    };
    let stride_uv = if layout.stride_uv > 0 {
        layout.stride_uv as usize
    } else {
        (target.width as usize).div_ceil(2) * 2
    };
    let uv_off = if layout.uv_offset > 0 {
        layout.uv_offset as usize
    } else {
        stride_y.saturating_mul(target.height as usize)
    };
    if uv_off > bytes.len() {
        return Err(format!(
            "NV12 uv_offset {uv_off} exceeds buffer len {}",
            bytes.len()
        ));
    }
    let frame = CpuNv12Frame {
        y: &bytes[..uv_off],
        stride_y,
        uv: &bytes[uv_off..],
        stride_uv,
        width: target.width,
        height: target.height,
    };
    // SAFETY: `target.surface` is a live `EGLSurface` owned by the current GL thread.
    unsafe {
        target.blitter.blit_nv12_to_surface(
            target.surface,
            target.width as i32,
            target.height as i32,
            frame,
            BlitTransform::default(),
            target.color_matrix,
            Some(pts_ns),
        )
    }
}

fn blit_rgba_bytes(
    target: &mut CpuBlitTarget<'_>,
    bytes: &[u8],
    stride_y: u32,
    format: asl_media::egl_blitter::CpuRgbaFormat,
    pts_ns: i64,
) -> Result<(), String> {
    let stride = if stride_y > 0 {
        stride_y as usize
    } else {
        (target.width as usize).saturating_mul(4)
    };
    let frame = CpuRgbaFrame {
        data: bytes,
        stride_bytes: stride,
        width: target.width,
        height: target.height,
        format,
    };
    // SAFETY: `target.surface` is a live `EGLSurface` owned by the current GL thread.
    unsafe {
        target.blitter.blit_rgba_to_surface(
            target.surface,
            target.width as i32,
            target.height as i32,
            frame,
            BlitTransform::default(),
            Some(pts_ns),
        )
    }
}
