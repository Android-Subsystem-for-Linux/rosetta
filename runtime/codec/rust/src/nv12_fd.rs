//! Zero-staging `MAP_SHARED` NV12 frame writer targeting kernel-sealed capture `memfd` descriptors,
//! built on `asl_media::mmap::RawMmap` and `asl_libyuv::android420_to_nv12_ptr`.

use std::collections::HashMap;
use std::os::fd::BorrowedFd;
use std::ptr;
use std::sync::{Arc, Mutex};

use asl_foundation::sync::MutexUnpoisonExt;
use asl_libyuv::{CropRect, YuvPlane, android420_to_nv12_ptr};
use asl_media::mmap::RawMmap;
use rustix::fs::fstat;
use rustix::mm::ProtFlags;

const MAX_CACHED_CAPTURE_SLOTS: usize = 32;
const MAX_CACHED_CAPTURE_MAP_BYTES: usize = 64 * 1024 * 1024;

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

#[derive(Clone, Copy)]
struct YuvSource {
    y: YuvPlane,
    u: YuvPlane,
    v: YuvPlane,
}

unsafe fn write_nv12_coded_to_mapped_ptr(
    src: YuvSource,
    coded_dims: Nv12PlaneDims,
    crop_dims: Nv12PlaneDims,
    crop: CropRect,
    dst_ptr: *mut u8,
    dst_size: usize,
) -> Result<WrittenNv12Layout, String> {
    if dst_size >= coded_dims.total {
        let full_rect = CropRect {
            x: 0,
            y: 0,
            width: coded_dims.width,
            height: coded_dims.height,
        };
        if planes_cover_rect(src.y, src.u, src.v, full_rect) {
            // Fast zero-staging path: source planes span the full coded surface.
            // SAFETY: `dst_ptr` covers `coded_dims.total` writable bytes and `full_rect` was
            // verified against source plane lengths above.
            unsafe {
                android420_to_nv12_ptr(src.y, src.u, src.v, full_rect, dst_ptr, coded_dims.total)?;
            }
        } else {
            // Source planes only cover the active crop; scatter into coded coordinates so
            // `uv_offset = coded_width * coded_height` still matches V4L2 `G_FMT` / `G_SELECTION`.
            let mut staged = vec![0u8; crop_dims.total];
            // SAFETY: `staged` covers `crop_dims.total` writable bytes; caller guarantees source
            // planes cover `crop`.
            unsafe {
                android420_to_nv12_ptr(
                    src.y,
                    src.u,
                    src.v,
                    crop,
                    staged.as_mut_ptr(),
                    crop_dims.total,
                )?;
            }
            // SAFETY: Write through raw pointers (avoiding `&mut [u8]` on `MAP_SHARED` memory);
            // all offsets stay strictly within `coded_dims.total <= dst_size`.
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

    if dst_size < crop_dims.total {
        return Err(format!(
            "capture memfd too small: {dst_size} < {}",
            crop_dims.total
        ));
    }

    // Pre-SourceChange undersized capture slot fallback: pack tightly at cropped geometry.
    // SAFETY: `dst_ptr` covers `crop_dims.total` writable bytes; caller guarantees valid source
    // planes disjoint from `dst_ptr`.
    unsafe {
        android420_to_nv12_ptr(src.y, src.u, src.v, crop, dst_ptr, crop_dims.total)?;
    }
    layout_from_dims(crop_dims, true)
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
    let map_len = if fd_size >= coded_dims.total {
        coded_dims.total
    } else {
        crop_dims.total
    };

    // SAFETY: `map_sealed_memfd` verifies `F_SEAL_SHRINK | F_SEAL_GROW` and size >= `map_len`.
    let map =
        unsafe { RawMmap::map_sealed_memfd(dst_fd, map_len, ProtFlags::READ | ProtFlags::WRITE) }
            .map_err(|e| format!("map sealed capture fd ({map_len} bytes): {e}"))?;

    // SAFETY: `map` covers `map_len` writable bytes and is disjoint from source planes.
    unsafe {
        write_nv12_coded_to_mapped_ptr(
            YuvSource { y, u, v },
            coded_dims,
            crop_dims,
            crop,
            map.as_mut_ptr(),
            map.len(),
        )
    }
}

struct CachedCaptureSlot {
    dev: i128,
    ino: i128,
    size: usize,
    map: RawMmap,
}

/// Bounded per-decoder cache of `MAP_SHARED` mappings for V4L2 capture `memfd` slots.
///
/// Sentry reuses the same sealed `memfd` inode across `QBUF` cycles for each `cap_index`;
/// keeping the VMA mapped eliminates per-frame `fcntl(F_GET_SEALS)` + `mmap`/`munmap` TLB
/// shootdowns while still validating `(st_dev, st_ino, st_size)` on every frame so `SourceChange`
/// reallocations replace the cached VMA transparently.
#[derive(Default)]
pub struct CaptureMmapCache {
    slots: Mutex<HashMap<u32, Arc<CachedCaptureSlot>>>,
}

impl CaptureMmapCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn remove(&self, cap_index: u32) {
        let old = self.slots.lock_unpoison().remove(&cap_index);
        drop(old);
    }

    pub fn clear(&self) {
        let drained: Vec<Arc<CachedCaptureSlot>> = self
            .slots
            .lock_unpoison()
            .drain()
            .map(|(_, slot)| slot)
            .collect();
        drop(drained);
    }

    fn get_or_map(
        &self,
        cap_index: u32,
        dst_fd: BorrowedFd<'_>,
        dev: i128,
        ino: i128,
        fd_size: usize,
    ) -> Result<Option<Arc<CachedCaptureSlot>>, String> {
        if fd_size == 0 || fd_size > MAX_CACHED_CAPTURE_MAP_BYTES {
            return Ok(None);
        }
        {
            let guard = self.slots.lock_unpoison();
            if let Some(existing) = guard.get(&cap_index) {
                if existing.dev == dev && existing.ino == ino && existing.size == fd_size {
                    return Ok(Some(Arc::clone(existing)));
                }
            } else if guard.len() >= MAX_CACHED_CAPTURE_SLOTS {
                return Ok(None);
            }
        }
        // SAFETY: `map_sealed_memfd` validates `F_SEAL_SHRINK | F_SEAL_GROW` and size >= `fd_size`;
        // keeping `RawMmap` alive pins the kernel shmem inode so `(st_dev, st_ino)` cannot be
        // recycled while cached, and Linux seals are monotonic (cannot be removed).
        let map = unsafe {
            RawMmap::map_sealed_memfd(dst_fd, fd_size, ProtFlags::READ | ProtFlags::WRITE)
        }
        .map_err(|e| format!("map sealed capture fd ({fd_size} bytes): {e}"))?;
        let entry = Arc::new(CachedCaptureSlot {
            dev,
            ino,
            size: fd_size,
            map,
        });
        let replaced = {
            let mut guard = self.slots.lock_unpoison();
            if !guard.contains_key(&cap_index) && guard.len() >= MAX_CACHED_CAPTURE_SLOTS {
                return Ok(Some(entry));
            }
            guard.insert(cap_index, Arc::clone(&entry))
        };
        drop(replaced);
        Ok(Some(entry))
    }

    /// Writes coded NV12 into `dst_fd` for capture slot `cap_index`, reusing the cached VMA when
    /// `(st_dev, st_ino, st_size)` matches.
    ///
    /// # Safety
    /// Same source-plane and disjointness preconditions as [`write_nv12_coded_to_sealed_fd`];
    /// caller must hold exclusive V4L2 slot ownership for `cap_index` during the write.
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors write_nv12_coded_to_sealed_fd with cap_index slot cache key"
    )]
    pub unsafe fn write_nv12_coded(
        &self,
        cap_index: u32,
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
        if fd_size < crop_dims.total {
            return Err(format!(
                "capture memfd too small: {fd_size} < {}",
                crop_dims.total
            ));
        }

        let dev = i128::from(stat.st_dev);
        let ino = i128::from(stat.st_ino);
        if let Some(slot) = self.get_or_map(cap_index, dst_fd, dev, ino, fd_size)? {
            // SAFETY: `slot` keeps `slot.map` mapped for the entire call; `slot.size == fd_size`
            // and caller holds exclusive slot ownership.
            return unsafe {
                write_nv12_coded_to_mapped_ptr(
                    YuvSource { y, u, v },
                    coded_dims,
                    crop_dims,
                    crop,
                    slot.map.as_mut_ptr(),
                    slot.size,
                )
            };
        }

        // SAFETY: Fallback for oversized or uncached slots upholds identical preconditions.
        unsafe { write_nv12_coded_to_sealed_fd(y, u, v, coded_width, coded_height, crop, dst_fd) }
    }

    #[cfg(test)]
    fn cached_ptr(&self, cap_index: u32) -> Option<usize> {
        self.slots
            .lock_unpoison()
            .get(&cap_index)
            .map(|s| s.map.as_ptr() as usize)
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.slots.lock_unpoison().len()
    }
}

#[cfg(test)]
#[path = "nv12_fd_tests.rs"]
mod tests;
