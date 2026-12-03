//! Host-allocated shared `memfd` 2D staging pool for `control.rs`.
//! Each entry owns a host `MAP_SHARED` mapping and a matching gfxstream 2D `ColorBuffer`.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::os::fd::{AsFd, OwnedFd};
use std::ptr::NonNull;

use log::warn;
use rustix::fs::{MemfdFlags, ftruncate, memfd_create};
use rustix::mm::{MapFlags, ProtFlags, mmap, munmap};

use crate::bridge;
use crate::proto::{PixelRect, is_opaque_fourcc, pack_rect_32bpp, upload_fourcc};

const MAX_SHM_DIMENSION: u32 = 8192;
const MAX_SHM_BYTES: usize = 64 * 1024 * 1024;

struct MappedShm {
    cb_handle: u32,
    width: u32,
    height: u32,
    stride: usize,
    upload_format: u32,
    swizzle_rb: bool,
    force_opaque: bool,
    ptr: NonNull<u8>,
    size: usize,
}

// SAFETY: `ptr` is an owned `MAP_SHARED` mapping accessed only from the single control thread.
unsafe impl Send for MappedShm {}

impl MappedShm {
    fn slice(&self) -> &[u8] {
        // SAFETY: `self.ptr` was mapped for `self.size` readable bytes and remains valid until Drop.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.size) }
    }
}

impl Drop for MappedShm {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` and `self.size` come from a matching `rustix::mm::mmap` call.
        let _ = unsafe { munmap(self.ptr.as_ptr().cast::<c_void>(), self.size) };
        bridge::destroy_2d_buffer(self.cb_handle);
    }
}

pub struct ShmPool {
    buffers: BTreeMap<u32, MappedShm>,
    pack_scratch: Vec<u8>,
    bgra_supported: bool,
}

pub struct CreatedShm {
    pub cb_handle: u32,
    pub size: u64,
    pub fd: OwnedFd,
}

impl ShmPool {
    pub fn new(bgra_supported: bool) -> Self {
        Self {
            buffers: BTreeMap::new(),
            pack_scratch: Vec::new(),
            bgra_supported,
        }
    }

    pub fn clear(&mut self) {
        self.buffers.clear();
    }

    pub fn destroy(&mut self, buffer_id: u32) -> Option<u32> {
        self.buffers.remove(&buffer_id).map(|b| b.cb_handle)
    }

    pub fn create(
        &mut self,
        buffer_id: u32,
        width: u32,
        height: u32,
        drm_fourcc: u32,
        req_stride: u32,
        req_size: u64,
    ) -> Result<CreatedShm, String> {
        if width == 0 || height == 0 || width > MAX_SHM_DIMENSION || height > MAX_SHM_DIMENSION {
            return Err(format!("invalid shm buffer dimensions {width}x{height}"));
        }
        let Some((upload_format, swizzle_rb)) = upload_fourcc(drm_fourcc, self.bgra_supported)
        else {
            return Err(format!("unsupported shm drm_fourcc 0x{drm_fourcc:08x}"));
        };
        let min_stride = (width as usize).saturating_mul(4);
        let stride = (req_stride as usize).max(min_stride);
        let computed_size = stride.saturating_mul(height as usize);
        let size = (req_size as usize).max(computed_size);
        if size == 0 || size > MAX_SHM_BYTES {
            return Err(format!("invalid shm buffer size {size} for id={buffer_id}"));
        }

        let fd = memfd_create(c"rosetta-shm", MemfdFlags::CLOEXEC)
            .map_err(|e| format!("memfd_create({buffer_id}): {e}"))?;
        ftruncate(&fd, size as u64).map_err(|e| format!("ftruncate({size}): {e}"))?;

        // SAFETY: Mapping a freshly created `memfd` of length `size` with read/write shared access.
        let ptr_void = unsafe {
            mmap(
                std::ptr::null_mut(),
                size,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::SHARED,
                fd.as_fd(),
                0,
            )
        }
        .map_err(|e| format!("mmap({size}): {e}"))?;
        let ptr = NonNull::new(ptr_void.cast::<u8>())
            .ok_or_else(|| format!("mmap({size}) returned null"))?;

        let Some(cb_handle) = bridge::create_2d_buffer(width as i32, height as i32, upload_format)
        else {
            // SAFETY: Undo the mapping created above on ColorBuffer allocation failure.
            let _ = unsafe { munmap(ptr.as_ptr().cast::<c_void>(), size) };
            return Err(format!("create_2d_buffer({width}x{height}) failed"));
        };

        self.buffers.insert(
            buffer_id,
            MappedShm {
                cb_handle,
                width,
                height,
                stride,
                upload_format,
                swizzle_rb,
                force_opaque: is_opaque_fourcc(drm_fourcc),
                ptr,
                size,
            },
        );
        Ok(CreatedShm {
            cb_handle,
            size: size as u64,
            fd,
        })
    }

    pub fn update(&mut self, buffer_id: u32, rect: PixelRect, offset: usize, req_stride: u32) {
        let Some(buf) = self.buffers.get(&buffer_id) else {
            warn!("shm_update for unknown buffer_id={buffer_id}");
            return;
        };
        if rect.width == 0 || rect.height == 0 {
            return;
        }
        if rect.x.saturating_add(rect.width) > buf.width as usize
            || rect.y.saturating_add(rect.height) > buf.height as usize
        {
            warn!(
                "shm_update rect ({},{} {}x{}) out of bounds for buffer {buffer_id} ({}x{})",
                rect.x, rect.y, rect.width, rect.height, buf.width, buf.height
            );
            return;
        }
        let stride = if req_stride > 0 {
            req_stride as usize
        } else {
            buf.stride
        };
        let data = buf.slice();
        if offset > data.len() {
            return;
        }
        let region = &data[offset..];

        // Fast path: full-width contiguous band with no BGRA->RGBA swizzle or alpha fixup uploads straight from memfd.
        let packed_row = rect.width.saturating_mul(4);
        let direct_slice =
            if !buf.swizzle_rb && !buf.force_opaque && rect.x == 0 && stride == packed_row {
                let start = rect.y.saturating_mul(stride);
                let len = rect.height.saturating_mul(stride);
                region.get(start..start.saturating_add(len))
            } else {
                None
            };

        let pixels = match direct_slice {
            Some(slice) => slice,
            None => {
                if let Err(err) = pack_rect_32bpp(
                    region,
                    stride,
                    rect,
                    buf.swizzle_rb,
                    buf.force_opaque,
                    &mut self.pack_scratch,
                ) {
                    warn!("pack_rect_32bpp(buffer={buffer_id}): {err}");
                    return;
                }
                self.pack_scratch.as_slice()
            }
        };

        if let Err(err) = bridge::update_2d_buffer(
            buf.cb_handle,
            rect.x as i32,
            rect.y as i32,
            rect.width as i32,
            rect.height as i32,
            buf.upload_format,
            pixels,
        ) {
            warn!("update_2d_buffer(buffer={buffer_id}): {err}");
        }
    }
}
