//! Zero-staging `MAP_SHARED` NV12 frame writer targeting kernel-sealed capture `memfd` descriptors,
//! built on `asl_media::mmap::RawMmap` and `asl_libyuv::android420_to_nv12_ptr`.

use std::os::fd::BorrowedFd;
use std::ptr;

use asl_libyuv::{CropRect, YuvPlane, android420_to_nv12_ptr};
use asl_media::mmap::RawMmap;
use rustix::fs::fstat;
use rustix::mm::ProtFlags;

/// Exact NV12 buffer layout written into a capture `memfd`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WrittenNv12Layout {
    pub width: u32,
    pub height: u32,
    pub stride_y: u32,
    pub stride_uv: u32,
    pub uv_offset: u32,
    /// `true` only when `dst_fd` was too small for the coded `(coded_w, coded_h)` surface
    /// (pre-`SourceChange` slot) and the writer fell back to tightly packed cropped NV12 at `(0,0)`.
    pub cropped_to_origin: bool,
}

#[derive(Clone, Copy, Debug)]
struct Nv12PlaneDims {
    width: usize,
    height: usize,
    stride_y: usize,
    stride_uv: usize,
    uv_h: usize,
    uv_offset: usize,
    total: usize,
}

fn compute_nv12_dims(width: usize, height: usize) -> Result<Nv12PlaneDims, String> {
    if width == 0 || height == 0 {
        return Err(format!("invalid empty NV12 dimensions {width}x{height}"));
    }
    let uv_offset = width
        .checked_mul(height)
        .ok_or_else(|| "NV12 Y plane size overflow".to_owned())?;
    let uv_w = width.div_ceil(2);
    let uv_h = height.div_ceil(2);
    let stride_uv = uv_w
        .checked_mul(2)
        .ok_or_else(|| "NV12 UV stride overflow".to_owned())?;
    let uv_size = stride_uv
        .checked_mul(uv_h)
        .ok_or_else(|| "NV12 UV plane size overflow".to_owned())?;
    let total = uv_offset
        .checked_add(uv_size)
        .ok_or_else(|| "NV12 total buffer size overflow".to_owned())?;
    Ok(Nv12PlaneDims {
        width,
        height,
        stride_y: width,
        stride_uv,
        uv_h,
        uv_offset,
        total,
    })
}

fn planes_cover_rect(y: YuvPlane, u: YuvPlane, v: YuvPlane, rect: CropRect) -> bool {
    let Some(y_end_row) = rect
        .y
        .checked_add(rect.height)
        .and_then(|r| r.checked_sub(1))
    else {
        return false;
    };
    let Some(y_end_col) = rect
        .x
        .checked_add(rect.width)
        .and_then(|c| c.checked_sub(1))
    else {
        return false;
    };
    let Some(y_need) = y_end_row
        .checked_mul(y.row_stride)
        .and_then(|r| r.checked_add(y_end_col.checked_mul(y.pixel_stride)?))
        .and_then(|o| o.checked_add(1))
    else {
        return false;
    };
    if y.len < y_need {
        return false;
    }

    let cx = rect.x / 2;
    let cy = rect.y / 2;
    let cw = rect.width.div_ceil(2);
    let ch = rect.height.div_ceil(2);
    let Some(c_end_row) = cy.checked_add(ch).and_then(|r| r.checked_sub(1)) else {
        return false;
    };
    let Some(c_end_col) = cx.checked_add(cw).and_then(|c| c.checked_sub(1)) else {
        return false;
    };
    for p in [u, v] {
        let Some(need) = c_end_row
            .checked_mul(p.row_stride)
            .and_then(|r| r.checked_add(c_end_col.checked_mul(p.pixel_stride)?))
            .and_then(|o| o.checked_add(1))
        else {
            return false;
        };
        if p.len < need {
            return false;
        }
    }
    true
}

fn layout_from_dims(
    dims: Nv12PlaneDims,
    cropped_to_origin: bool,
) -> Result<WrittenNv12Layout, String> {
    Ok(WrittenNv12Layout {
        width: u32::try_from(dims.width)
            .map_err(|_| format!("NV12 width={} overflows u32", dims.width))?,
        height: u32::try_from(dims.height)
            .map_err(|_| format!("NV12 height={} overflows u32", dims.height))?,
        stride_y: u32::try_from(dims.stride_y)
            .map_err(|_| format!("NV12 stride_y={} overflows u32", dims.stride_y))?,
        stride_uv: u32::try_from(dims.stride_uv)
            .map_err(|_| format!("NV12 stride_uv={} overflows u32", dims.stride_uv))?,
        uv_offset: u32::try_from(dims.uv_offset)
            .map_err(|_| format!("NV12 uv_offset={} overflows u32", dims.uv_offset))?,
        cropped_to_origin,
    })
}

/// Validates `dst_fd` via `RawMmap::map_sealed_memfd` and writes NV12 matching the negotiated coded
/// surface `(coded_width, coded_height)` so `uv_offset = coded_width * coded_height` aligns with
/// V4L2 `G_FMT` / `G_SELECTION(COMPOSE)` (preventing vertical chroma shift on e.g. 1920x1080 in
/// 1920x1088).
///
/// When `dst_fd` is smaller than the full coded surface (a pre-`SourceChange` capture slot sized
/// to cropped dimensions), falls back to packed cropped NV12 and sets `cropped_to_origin = true`.
///
/// # Safety
/// `y.ptr`, `u.ptr`, and `v.ptr` must uphold the source-plane readability and backing-allocation
/// preconditions of [`asl_libyuv::android420_to_nv12_ptr`] for the duration of the call, and
/// must not alias the memory backed by `dst_fd`.
pub unsafe fn write_nv12_coded_to_sealed_fd(
    y: YuvPlane,
    u: YuvPlane,
    v: YuvPlane,
    coded_width: usize,
    coded_height: usize,
    crop: CropRect,
    dst_fd: BorrowedFd<'_>,
) -> Result<WrittenNv12Layout, String> {
    let crop_dims = compute_nv12_dims(crop.width, crop.height)?;
    let eff_coded_w = coded_width.max(crop.x.saturating_add(crop.width));
    let eff_coded_h = coded_height.max(crop.y.saturating_add(crop.height));
    let coded_dims = compute_nv12_dims(eff_coded_w, eff_coded_h)?;

    let stat = fstat(dst_fd).map_err(|e| format!("fstat sealed capture fd: {e}"))?;
    let fd_size = usize::try_from(stat.st_size).unwrap_or(0);

    if fd_size >= coded_dims.total {
        // SAFETY: `map_sealed_memfd` verifies `F_SEAL_SHRINK | F_SEAL_GROW` and size >= `total`.
        let map = unsafe {
            RawMmap::map_sealed_memfd(dst_fd, coded_dims.total, ProtFlags::READ | ProtFlags::WRITE)
        }
        .map_err(|e| format!("map sealed capture fd ({} bytes): {e}", coded_dims.total))?;

        let full_rect = CropRect {
            x: 0,
            y: 0,
            width: coded_dims.width,
            height: coded_dims.height,
        };
        if planes_cover_rect(y, u, v, full_rect) {
            // Fast zero-staging path: source planes span the full coded surface.
            // SAFETY: `map.as_mut_ptr()` covers `coded_dims.total` writable bytes and `full_rect`
            // was verified against source plane lengths above.
            unsafe {
                android420_to_nv12_ptr(y, u, v, full_rect, map.as_mut_ptr(), coded_dims.total)?;
            }
        } else {
            // Source planes only cover the active crop; scatter into coded coordinates so
            // `uv_offset = coded_width * coded_height` still matches V4L2 `G_FMT` / `G_SELECTION`.
            let mut staged = vec![0u8; crop_dims.total];
            // SAFETY: `staged` covers `crop_dims.total` writable bytes; caller guarantees source
            // planes cover `crop`.
            unsafe {
                android420_to_nv12_ptr(y, u, v, crop, staged.as_mut_ptr(), crop_dims.total)?;
            }
            let dst_ptr = map.as_mut_ptr();
            // SAFETY: Write through raw pointers (avoiding `&mut [u8]` on `MAP_SHARED` memory);
            // all offsets stay strictly within `coded_dims.total <= map.len()`.
            unsafe {
                ptr::write_bytes(dst_ptr, 0, coded_dims.total);
                for r in 0..crop_dims.height {
                    let s_off = r * crop_dims.stride_y;
                    let d_off = (crop.y + r) * coded_dims.stride_y + crop.x;
                    ptr::copy_nonoverlapping(
                        staged.as_ptr().add(s_off),
                        dst_ptr.add(d_off),
                        crop_dims.width,
                    );
                }
                let uv_x = crop.x & !1;
                let uv_y = crop.y / 2;
                let uv_copy = crop_dims
                    .stride_uv
                    .min(coded_dims.stride_uv.saturating_sub(uv_x));
                for r in 0..crop_dims.uv_h.min(coded_dims.uv_h.saturating_sub(uv_y)) {
                    let s_off = crop_dims.uv_offset + r * crop_dims.stride_uv;
                    let d_off = coded_dims.uv_offset + (uv_y + r) * coded_dims.stride_uv + uv_x;
                    ptr::copy_nonoverlapping(
                        staged.as_ptr().add(s_off),
                        dst_ptr.add(d_off),
                        uv_copy,
                    );
                }
            }
        }
        return layout_from_dims(coded_dims, false);
    }

    // Pre-SourceChange undersized capture slot fallback: pack tightly at cropped geometry.
    // SAFETY: `map_sealed_memfd` verifies `F_SEAL_SHRINK | F_SEAL_GROW` and size >= `total`.
    let map = unsafe {
        RawMmap::map_sealed_memfd(dst_fd, crop_dims.total, ProtFlags::READ | ProtFlags::WRITE)
    }
    .map_err(|e| format!("map sealed capture fd ({} bytes): {e}", crop_dims.total))?;

    // SAFETY: `map.as_mut_ptr()` covers `crop_dims.total` writable bytes; caller guarantees valid
    // source planes disjoint from `dst_fd`.
    unsafe {
        android420_to_nv12_ptr(y, u, v, crop, map.as_mut_ptr(), crop_dims.total)?;
    }
    layout_from_dims(crop_dims, true)
}

#[cfg(test)]
mod tests {
    use std::os::fd::{AsFd, OwnedFd};

    use asl_libyuv::{CropRect, YuvPlane};
    use asl_media::mmap::RawMmap;
    use rustix::mm::ProtFlags;

    use super::write_nv12_coded_to_sealed_fd;

    fn make_sealed_fd(size: u64) -> OwnedFd {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, ftruncate, memfd_create};
            let fd = memfd_create(
                "asl-nv12-test",
                MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
            )
            .expect("memfd_create");
            ftruncate(&fd, size).expect("ftruncate");
            fcntl_add_seals(&fd, SealFlags::SHRINK | SealFlags::GROW).expect("seals");
            fd
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            use std::sync::atomic::{AtomicU64, Ordering};
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("asl-nv12-test-{}-{id}.tmp", std::process::id()));
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)
                .expect("create temp file");
            let _ = std::fs::remove_file(&path);
            file.set_len(size).expect("set_len");
            file.into()
        }
    }

    #[test]
    fn nv12_1080p_in_1088_coded_surface_keeps_chroma_aligned_at_coded_uv_offset() {
        let coded_w = 1920usize;
        let coded_h = 1088usize;
        let crop_h = 1080usize;
        let coded_total = coded_w * coded_h * 3 / 2;

        // Distinct row-tagged Y and UV planes so any 16-row (8 UV-row) shift is immediately caught.
        let mut y_src = vec![0u8; coded_w * coded_h];
        for row in 0..coded_h {
            y_src[row * coded_w..(row + 1) * coded_w].fill((row % 251) as u8);
        }
        let uv_w = coded_w / 2;
        let uv_h = coded_h / 2;
        let mut u_src = vec![0u8; uv_w * uv_h];
        let mut v_src = vec![0u8; uv_w * uv_h];
        for row in 0..uv_h {
            u_src[row * uv_w..(row + 1) * uv_w].fill(((row * 3 + 17) % 251) as u8);
            v_src[row * uv_w..(row + 1) * uv_w].fill(((row * 5 + 41) % 251) as u8);
        }

        let y_plane = YuvPlane {
            ptr: y_src.as_ptr(),
            len: y_src.len(),
            row_stride: coded_w,
            pixel_stride: 1,
        };
        let u_plane = YuvPlane {
            ptr: u_src.as_ptr(),
            len: u_src.len(),
            row_stride: uv_w,
            pixel_stride: 1,
        };
        let v_plane = YuvPlane {
            ptr: v_src.as_ptr(),
            len: v_src.len(),
            row_stride: uv_w,
            pixel_stride: 1,
        };
        let crop = CropRect {
            x: 0,
            y: 0,
            width: coded_w,
            height: crop_h,
        };

        // 1. Full coded-size capture fd (normal V4L2 ReadFrame / post-SourceChange path).
        let fd = make_sealed_fd(coded_total as u64);
        // SAFETY: `y_src`/`u_src`/`v_src` live for the call and are disjoint from `fd`.
        let layout = unsafe {
            write_nv12_coded_to_sealed_fd(
                y_plane,
                u_plane,
                v_plane,
                coded_w,
                coded_h,
                crop,
                fd.as_fd(),
            )
        }
        .expect("write coded NV12");
        assert_eq!(layout.width, 1920);
        assert_eq!(layout.height, 1088);
        assert_eq!(layout.stride_y, 1920);
        assert_eq!(layout.stride_uv, 1920);
        assert_eq!(layout.uv_offset, (1920 * 1088) as u32);
        assert!(!layout.cropped_to_origin);

        // SAFETY: Reading back from test fd after writer unmapped.
        let map = unsafe { RawMmap::map_sealed_memfd(fd.as_fd(), coded_total, ProtFlags::READ) }
            .expect("mmap coded");
        let bytes = map.as_slice();
        // Verify row 0 and last visible row (1079) luma and corresponding UV rows (0 and 539)
        // sit at exact `uv_offset = 1920 * 1088` with zero vertical chroma shift.
        assert_eq!(bytes[0], 0);
        assert_eq!(bytes[1079 * coded_w], (1079 % 251) as u8);
        let uv_base = coded_w * coded_h;
        assert_eq!(bytes[uv_base], 17);
        assert_eq!(bytes[uv_base + 1], 41);
        let uv_row_539 = uv_base + 539 * coded_w;
        assert_eq!(bytes[uv_row_539], ((539 * 3 + 17) % 251) as u8);
        assert_eq!(bytes[uv_row_539 + 1], ((539 * 5 + 41) % 251) as u8);

        // 2. Source planes only sized to cropped 1920x1080 into 1920x1088 coded fd (scatter path).
        let y_crop_plane = YuvPlane {
            ptr: y_src.as_ptr(),
            len: coded_w * crop_h,
            row_stride: coded_w,
            pixel_stride: 1,
        };
        let u_crop_plane = YuvPlane {
            ptr: u_src.as_ptr(),
            len: uv_w * (crop_h / 2),
            row_stride: uv_w,
            pixel_stride: 1,
        };
        let v_crop_plane = YuvPlane {
            ptr: v_src.as_ptr(),
            len: uv_w * (crop_h / 2),
            row_stride: uv_w,
            pixel_stride: 1,
        };
        let fd_scatter = make_sealed_fd(coded_total as u64);
        // SAFETY: Source buffers are valid for cropped lengths and disjoint from `fd_scatter`.
        let scatter_layout = unsafe {
            write_nv12_coded_to_sealed_fd(
                y_crop_plane,
                u_crop_plane,
                v_crop_plane,
                coded_w,
                coded_h,
                crop,
                fd_scatter.as_fd(),
            )
        }
        .expect("write scattered NV12");
        assert_eq!(scatter_layout, layout);
        // SAFETY: Reading back from test fd after writer unmapped.
        let map_s =
            unsafe { RawMmap::map_sealed_memfd(fd_scatter.as_fd(), coded_total, ProtFlags::READ) }
                .expect("mmap scatter");
        let sbytes = map_s.as_slice();
        assert_eq!(sbytes[uv_base], 17);
        assert_eq!(sbytes[uv_base + 1], 41);
        assert_eq!(sbytes[uv_row_539], ((539 * 3 + 17) % 251) as u8);
        assert_eq!(sbytes[uv_row_539 + 1], ((539 * 5 + 41) % 251) as u8);

        // 3. Undersized pre-SourceChange capture fd (sized for 1920x1080) falls back cleanly.
        let cropped_total = coded_w * crop_h * 3 / 2;
        let fd_small = make_sealed_fd(cropped_total as u64);
        // SAFETY: Source buffers are valid and disjoint from `fd_small`.
        let small_layout = unsafe {
            write_nv12_coded_to_sealed_fd(
                y_plane,
                u_plane,
                v_plane,
                coded_w,
                coded_h,
                crop,
                fd_small.as_fd(),
            )
        }
        .expect("write fallback cropped NV12");
        assert_eq!(small_layout.width, 1920);
        assert_eq!(small_layout.height, 1080);
        assert_eq!(small_layout.uv_offset, (1920 * 1080) as u32);
        assert!(small_layout.cropped_to_origin);
    }
}
