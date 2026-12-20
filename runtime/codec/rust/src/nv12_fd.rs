//! Zero-staging `MAP_SHARED` NV12 frame writer targeting kernel-sealed capture `memfd` descriptors,
//! built on `asl_media::mmap::RawMmap` and `asl_libyuv::android420_to_nv12_ptr`.

use std::os::fd::BorrowedFd;

use asl_libyuv::{CropRect, YuvPlane, android420_to_nv12_ptr};
use asl_media::mmap::RawMmap;
use rustix::mm::ProtFlags;

/// Validates `dst_fd` via `RawMmap::map_sealed_memfd` and writes contiguous NV12 bytes directly
/// through a raw pointer without intermediate heap staging.
///
/// Returns `(stride_y, stride_uv, uv_offset)`.
///
/// # Safety
/// `y.ptr`, `u.ptr`, and `v.ptr` must uphold the source-plane readability and backing-allocation
/// preconditions of [`asl_libyuv::android420_to_nv12_ptr`] for the duration of the call, and
/// must not alias the memory backed by `dst_fd`.
pub unsafe fn write_nv12_to_sealed_fd(
    y: YuvPlane,
    u: YuvPlane,
    v: YuvPlane,
    crop: CropRect,
    dst_fd: BorrowedFd<'_>,
) -> Result<(u32, u32, u32), String> {
    if crop.width == 0 || crop.height == 0 {
        return Err(format!("invalid empty crop {}x{}", crop.width, crop.height));
    }
    let y_size = crop
        .width
        .checked_mul(crop.height)
        .ok_or_else(|| "NV12 Y plane size overflow".to_owned())?;
    let uv_w = crop.width.div_ceil(2);
    let uv_h = crop.height.div_ceil(2);
    let uv_row_bytes = uv_w
        .checked_mul(2)
        .ok_or_else(|| "NV12 UV stride overflow".to_owned())?;
    let uv_size = uv_row_bytes
        .checked_mul(uv_h)
        .ok_or_else(|| "NV12 UV plane size overflow".to_owned())?;
    let total = y_size
        .checked_add(uv_size)
        .ok_or_else(|| "NV12 total buffer size overflow".to_owned())?;

    // SAFETY: `map_sealed_memfd` verifies `F_SEAL_SHRINK | F_SEAL_GROW` and size >= `total`;
    // `RawMmap` unmaps before this function returns, and the V4L2 slot is host-owned while queued.
    let map =
        unsafe { RawMmap::map_sealed_memfd(dst_fd, total, ProtFlags::READ | ProtFlags::WRITE) }
            .map_err(|e| format!("map sealed capture fd ({total} bytes): {e}"))?;

    // SAFETY: `map.as_mut_ptr()` covers `total` writable `MAP_SHARED` bytes; caller guarantees
    // valid source planes disjoint from `dst_fd`.
    unsafe {
        android420_to_nv12_ptr(y, u, v, crop, map.as_mut_ptr(), total)?;
    }

    let stride_y = u32::try_from(crop.width)
        .map_err(|_| format!("NV12 stride_y={} overflows u32", crop.width))?;
    let stride_uv = u32::try_from(uv_row_bytes)
        .map_err(|_| format!("NV12 stride_uv={uv_row_bytes} overflows u32"))?;
    let uv_offset =
        u32::try_from(y_size).map_err(|_| format!("NV12 uv_offset={y_size} overflows u32"))?;
    Ok((stride_y, stride_uv, uv_offset))
}
