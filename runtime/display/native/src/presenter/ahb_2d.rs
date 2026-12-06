//! Native `AHardwareBuffer` (API 26+) backing store for 2D `wl_shm` and cursor surfaces, plus
//! unified RAII `OwnedAhb` resolution across native 2D handles and headless gfxstream 3D handles.

use std::collections::HashMap;
use std::ffi::c_void;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rustix::io::pread;

use crate::bridge::{self, ShmSource, ShmUploadError};
use crate::pixel::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888, PixelRect,
    copy_swizzle_bgra_to_rgba_row, is_opaque_fourcc,
};
use crate::video::store::{VIDEO_FRAME_ID_BASE, VideoFrameStore, is_video_frame_handle};

/// Disjoint handle space above Kumquat 3D resource IDs (`0x4000_0000..0x7fff_ffff`).
pub const NATIVE_2D_ID_BASE: u32 = 0x8000_0000;

pub const AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM: u32 = 1;
pub const AHARDWAREBUFFER_FORMAT_R8G8B8X8_UNORM: u32 = 2;
pub const AHARDWAREBUFFER_FORMAT_B8G8R8A8_UNORM: u32 = 5;

pub const AHARDWAREBUFFER_USAGE_CPU_WRITE_OFTEN: u64 = 3 << 4;
pub const AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE: u64 = 1 << 8;
pub const AHARDWAREBUFFER_USAGE_GPU_FRAMEBUFFER: u64 = 1 << 9;
pub const AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY: u64 = 1 << 11;

const UNSEALED_STRIP_BYTES: usize = 64 * 1024;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct AHardwareBufferDesc {
    pub width: u32,
    pub height: u32,
    pub layers: u32,
    pub format: u32,
    pub usage: u64,
    pub stride: u32,
    pub rfu0: u32,
    pub rfu1: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ARect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

unsafe extern "C" {
    fn AHardwareBuffer_allocate(
        desc: *const AHardwareBufferDesc,
        out_buffer: *mut *mut c_void,
    ) -> libc::c_int;
    fn AHardwareBuffer_acquire(buffer: *mut c_void);
    fn AHardwareBuffer_release(buffer: *mut c_void);
    fn AHardwareBuffer_describe(buffer: *const c_void, out_desc: *mut AHardwareBufferDesc);
    fn AHardwareBuffer_lock(
        buffer: *mut c_void,
        usage: u64,
        fence: i32,
        rect: *const ARect,
        out_virtual_address: *mut *mut c_void,
    ) -> libc::c_int;
    fn AHardwareBuffer_unlock(buffer: *mut c_void, fence: *mut i32) -> libc::c_int;
}

/// Probes once whether Android's gralloc/HAL accepts `HAL_PIXEL_FORMAT_BGRA_8888` (`5`)
/// for direct overlay & GPU-sampled `AHardwareBuffer`s without CPU channel swizzling.
pub fn supports_bgra_ahb() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        let desc = AHardwareBufferDesc {
            width: 16,
            height: 16,
            layers: 1,
            format: AHARDWAREBUFFER_FORMAT_B8G8R8A8_UNORM,
            usage: AHARDWAREBUFFER_USAGE_CPU_WRITE_OFTEN
                | AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE
                | AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY,
            stride: 0,
            rfu0: 0,
            rfu1: 0,
        };
        let ok = OwnedAhb::allocate(desc).is_some();
        log::info!("Native2dStore: native BGRA_8888 AHB overlay supported={ok}");
        ok
    })
}

/// RAII wrapper around one owned `AHardwareBuffer*` reference.
pub struct OwnedAhb(NonNull<c_void>);

// SAFETY: Android `AHardwareBuffer` refcounting and immutable descriptor metadata are thread-safe.
unsafe impl Send for OwnedAhb {}
// SAFETY: Shared references only inspect metadata or pass the raw pointer to thread-safe NDK APIs.
unsafe impl Sync for OwnedAhb {}

impl OwnedAhb {
    /// Wraps an already-acquired non-null `AHardwareBuffer*`.
    ///
    /// # Safety
    /// Caller transfers ownership of one `AHardwareBuffer` reference to `OwnedAhb`.
    pub unsafe fn from_raw(ptr: NonNull<c_void>) -> Self {
        Self(ptr)
    }

    pub fn allocate(desc: AHardwareBufferDesc) -> Option<Self> {
        let mut out: *mut c_void = std::ptr::null_mut();
        // SAFETY: `desc` and `out` are valid stack pointers for `AHardwareBuffer_allocate`.
        let rc = unsafe { AHardwareBuffer_allocate(&desc, &mut out) };
        if rc == 0 {
            NonNull::new(out).map(Self)
        } else {
            None
        }
    }

    pub fn as_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }

    pub fn clone_ref(&self) -> Self {
        // SAFETY: `self.0` is a live `AHardwareBuffer*`; acquiring one extra ref for the clone.
        unsafe { AHardwareBuffer_acquire(self.0.as_ptr()) };
        Self(self.0)
    }

    pub fn describe(&self) -> AHardwareBufferDesc {
        let mut desc = AHardwareBufferDesc::default();
        // SAFETY: `self.0` is a live `AHardwareBuffer*` and `desc` is writable stack storage.
        unsafe { AHardwareBuffer_describe(self.0.as_ptr(), &mut desc) };
        desc
    }
}

impl Drop for OwnedAhb {
    fn drop(&mut self) {
        // SAFETY: Matching the owned `AHardwareBuffer` reference held by `self`.
        unsafe { AHardwareBuffer_release(self.0.as_ptr()) };
    }
}

pub fn is_native_2d_handle(cb_handle: u32) -> bool {
    (NATIVE_2D_ID_BASE..VIDEO_FRAME_ID_BASE).contains(&cb_handle)
}

struct Native2dEntry {
    ahb: OwnedAhb,
    width: usize,
    height: usize,
    stride_px: usize,
    cpu_swizzle_rb: bool,
    gpu_swizzle_rb: bool,
}

struct StoreInner {
    next_id: u32,
    entries: HashMap<u32, Native2dEntry>,
}

/// Thread-safe native `AHardwareBuffer` store for host-managed 2D `wl_shm` and cursor layers,
/// optionally attached to `VideoFrameStore` for zero-copy hardware-decoded video frames.
pub struct Native2dStore {
    inner: Mutex<StoreInner>,
    allow_gpu_swizzle: AtomicBool,
    video_frames: Option<Arc<VideoFrameStore>>,
}

impl Default for Native2dStore {
    fn default() -> Self {
        Self::new()
    }
}

impl Native2dStore {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(StoreInner {
                next_id: NATIVE_2D_ID_BASE,
                entries: HashMap::new(),
            }),
            allow_gpu_swizzle: AtomicBool::new(false),
            video_frames: None,
        }
    }

    pub fn with_video_frames(video_frames: Arc<VideoFrameStore>) -> Self {
        Self {
            inner: Mutex::new(StoreInner {
                next_id: NATIVE_2D_ID_BASE,
                entries: HashMap::new(),
            }),
            allow_gpu_swizzle: AtomicBool::new(false),
            video_frames: Some(video_frames),
        }
    }

    /// Enables GPU shader R/B swizzle (zero CPU swizzle) when the active presenter is Tier 2
    /// `NativeEglPresenter` (API 26–28) rather than Tier 1 `ASurfaceControl` HWC direct overlay.
    pub fn set_allow_gpu_swizzle(&self, allow: bool) {
        self.allow_gpu_swizzle.store(allow, Ordering::Release);
    }

    pub fn needs_rb_swizzle(&self, handle: u32) -> bool {
        if !is_native_2d_handle(handle) {
            return false;
        }
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .get(&handle)
            .is_some_and(|e| e.gpu_swizzle_rb)
    }

    pub fn create(&self, width: i32, height: i32, drm_fourcc: u32) -> Option<u32> {
        if width <= 0 || height <= 0 {
            return None;
        }
        let bgra = match drm_fourcc {
            DRM_FORMAT_ARGB8888 | DRM_FORMAT_XRGB8888 => true,
            DRM_FORMAT_ABGR8888 | DRM_FORMAT_XBGR8888 => false,
            _ => return None,
        };
        let use_native_bgra = bgra && supports_bgra_ahb();
        let format = if use_native_bgra {
            AHARDWAREBUFFER_FORMAT_B8G8R8A8_UNORM
        } else if is_opaque_fourcc(drm_fourcc) {
            AHARDWAREBUFFER_FORMAT_R8G8B8X8_UNORM
        } else {
            AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM
        };
        let gpu_swizzle_rb =
            bgra && !use_native_bgra && self.allow_gpu_swizzle.load(Ordering::Acquire);
        let cpu_swizzle_rb = bgra && !use_native_bgra && !gpu_swizzle_rb;

        let mut desc = AHardwareBufferDesc {
            width: width as u32,
            height: height as u32,
            layers: 1,
            format,
            usage: AHARDWAREBUFFER_USAGE_CPU_WRITE_OFTEN
                | AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE
                | AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY,
            stride: 0,
            rfu0: 0,
            rfu1: 0,
        };
        let ahb = OwnedAhb::allocate(desc).or_else(|| {
            desc.usage &= !AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY;
            OwnedAhb::allocate(desc)
        })?;
        let actual = ahb.describe();
        let stride_px = (actual.stride as usize).max(width as usize);

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let id = alloc_2d_id(&mut guard);
        guard.entries.insert(
            id,
            Native2dEntry {
                ahb,
                width: width as usize,
                height: height as usize,
                stride_px,
                cpu_swizzle_rb,
                gpu_swizzle_rb,
            },
        );
        Some(id)
    }

    /// Streams dirty 32bpp pixels directly from a sealed `wl_shm` slice or unsealed `wl_shm` FD
    /// into the locked `AHardwareBuffer`, avoiding full-frame intermediate staging buffers and
    /// write-combining CPU reads.
    pub fn upload(
        &self,
        handle: u32,
        rect: PixelRect,
        source: ShmSource<'_>,
    ) -> Result<(), ShmUploadError> {
        if rect.width == 0 || rect.height == 0 {
            return Err(ShmUploadError::Backend(format!(
                "empty 2D AHB rect ({},{},{}x{})",
                rect.x, rect.y, rect.width, rect.height
            )));
        }
        let (ahb, stride_px, cpu_swizzle_rb) = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(entry) = guard.entries.get(&handle) else {
                return Err(ShmUploadError::Backend(format!(
                    "unknown 2D AHB handle {handle}"
                )));
            };
            if rect
                .x
                .checked_add(rect.width)
                .is_none_or(|e| e > entry.width)
                || rect
                    .y
                    .checked_add(rect.height)
                    .is_none_or(|e| e > entry.height)
            {
                return Err(ShmUploadError::Backend(format!(
                    "2D AHB rect ({},{} {}x{}) exceeds {}x{}",
                    rect.x, rect.y, rect.width, rect.height, entry.width, entry.height
                )));
            }
            (entry.ahb.clone_ref(), entry.stride_px, entry.cpu_swizzle_rb)
        };

        let lock_rect = ARect {
            left: rect.x as i32,
            top: rect.y as i32,
            right: (rect.x + rect.width) as i32,
            bottom: (rect.y + rect.height) as i32,
        };
        let mut vaddr: *mut c_void = std::ptr::null_mut();
        // SAFETY: `ahb` is a live owned `AHardwareBuffer` allocated with `CPU_WRITE_OFTEN`.
        let rc = unsafe {
            AHardwareBuffer_lock(
                ahb.as_ptr(),
                AHARDWAREBUFFER_USAGE_CPU_WRITE_OFTEN,
                -1,
                &lock_rect,
                &mut vaddr,
            )
        };
        if rc != 0 || vaddr.is_null() {
            return Err(ShmUploadError::Backend(format!(
                "AHardwareBuffer_lock(handle={handle}, {},{} {}x{}) failed (rc={rc})",
                rect.x, rect.y, rect.width, rect.height
            )));
        }

        let dst_stride_bytes = stride_px * 4;
        let base = vaddr.cast::<u8>();
        let write_res = match source {
            ShmSource::Slice { data, src_stride } => {
                // SAFETY: `base` covers `entry.height * dst_stride_bytes` writable bytes; rect bounds verified above.
                unsafe {
                    upload_slice_into_locked(
                        base,
                        dst_stride_bytes,
                        rect,
                        data,
                        src_stride,
                        cpu_swizzle_rb,
                    )
                }
            }
            ShmSource::Fd {
                fd,
                base_offset,
                src_stride,
            } => {
                // SAFETY: `base` covers `entry.height * dst_stride_bytes` writable bytes; rect bounds verified above.
                unsafe {
                    upload_fd_into_locked(
                        base,
                        dst_stride_bytes,
                        rect,
                        fd,
                        base_offset,
                        src_stride,
                        cpu_swizzle_rb,
                    )
                }
            }
        };

        // SAFETY: Always balances the successful `AHardwareBuffer_lock` even on upload error.
        let unlock_rc = unsafe { AHardwareBuffer_unlock(ahb.as_ptr(), std::ptr::null_mut()) };
        write_res?;
        if unlock_rc != 0 {
            return Err(ShmUploadError::Backend(format!(
                "AHardwareBuffer_unlock(handle={handle}) failed (rc={unlock_rc})"
            )));
        }
        Ok(())
    }

    pub fn acquire_ahb(&self, handle: u32) -> Option<OwnedAhb> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.entries.get(&handle).map(|e| e.ahb.clone_ref())
    }

    pub fn destroy(&self, handle: u32) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.entries.remove(&handle);
    }
}

/// # Safety
/// `base` must point to a writable locked AHB of at least `(rect.y + rect.height) * dst_stride_bytes` bytes
/// with `(rect.x + rect.width) * 4 <= dst_stride_bytes`.
unsafe fn upload_slice_into_locked(
    base: *mut u8,
    dst_stride_bytes: usize,
    rect: PixelRect,
    data: &[u8],
    src_stride: usize,
    cpu_swizzle_rb: bool,
) -> Result<(), ShmUploadError> {
    let row_bytes = rect.width * 4;
    let x_bytes = rect.x * 4;
    if x_bytes + row_bytes > src_stride || (rect.y + rect.height) * src_stride > data.len() {
        return Err(ShmUploadError::InvalidSource("shm slice bounds exceeded"));
    }

    if !cpu_swizzle_rb
        && rect.x == 0
        && src_stride == dst_stride_bytes
        && row_bytes == dst_stride_bytes
    {
        let total = rect.height * dst_stride_bytes;
        // SAFETY: Full-width contiguous band within both `data` and locked AHB bounds.
        unsafe {
            std::ptr::copy_nonoverlapping(
                data.as_ptr().add(rect.y * src_stride),
                base.add(rect.y * dst_stride_bytes),
                total,
            );
        }
        return Ok(());
    }

    for row in 0..rect.height {
        let y = rect.y + row;
        let src_start = y * src_stride + x_bytes;
        let dst_start = y * dst_stride_bytes + x_bytes;
        let src_row = &data[src_start..src_start + row_bytes];
        // SAFETY: Destination row lies strictly within locked AHB bounds.
        let dst_row = unsafe { std::slice::from_raw_parts_mut(base.add(dst_start), row_bytes) };
        if cpu_swizzle_rb {
            copy_swizzle_bgra_to_rgba_row(src_row, dst_row);
        } else {
            dst_row.copy_from_slice(src_row);
        }
    }
    Ok(())
}

/// # Safety
/// `base` must point to a writable locked AHB of at least `(rect.y + rect.height) * dst_stride_bytes` bytes
/// with `(rect.x + rect.width) * 4 <= dst_stride_bytes`.
unsafe fn upload_fd_into_locked(
    base: *mut u8,
    dst_stride_bytes: usize,
    rect: PixelRect,
    fd: BorrowedFd<'_>,
    base_offset: usize,
    src_stride: usize,
    cpu_swizzle_rb: bool,
) -> Result<(), ShmUploadError> {
    let row_bytes = rect.width * 4;
    let x_bytes = rect.x * 4;
    if x_bytes + row_bytes > src_stride {
        return Err(ShmUploadError::InvalidSource("shm rect exceeds stride"));
    }
    let first_row_off = rect
        .y
        .checked_mul(src_stride)
        .and_then(|v| base_offset.checked_add(v))
        .ok_or(ShmUploadError::InvalidSource("shm offset overflow"))?;

    // Contiguous full-width without CPU swizzle: write-only direct `pread` into locked AHB.
    if !cpu_swizzle_rb
        && rect.x == 0
        && src_stride == dst_stride_bytes
        && row_bytes == dst_stride_bytes
    {
        let total = rect.height * dst_stride_bytes;
        // SAFETY: Contiguous band lies strictly inside locked AHB bounds.
        let dst =
            unsafe { std::slice::from_raw_parts_mut(base.add(rect.y * dst_stride_bytes), total) };
        return pread_exact(fd, dst, first_row_off as u64);
    }

    // Stream through a small L2-resident strip buffer so we never read back from write-combining
    // gralloc memory when swizzling or repacking strided partial damage.
    let rows_per_strip = (UNSEALED_STRIP_BYTES / src_stride).max(1).min(rect.height);
    let mut stack_strip = [0u8; UNSEALED_STRIP_BYTES];
    let mut heap_strip: Vec<u8> = Vec::new();
    let strip: &mut [u8] = if rows_per_strip * src_stride <= UNSEALED_STRIP_BYTES {
        &mut stack_strip[..rows_per_strip * src_stride]
    } else {
        heap_strip.resize(rows_per_strip * src_stride, 0);
        heap_strip.as_mut_slice()
    };

    let mut row_start = 0usize;
    while row_start < rect.height {
        let chunk_rows = (rect.height - row_start).min(rows_per_strip);
        let chunk_bytes = chunk_rows * src_stride;
        let file_off = first_row_off + row_start * src_stride;
        pread_exact(fd, &mut strip[..chunk_bytes], file_off as u64)?;
        for r in 0..chunk_rows {
            let y = rect.y + row_start + r;
            let src_row = &strip[r * src_stride + x_bytes..r * src_stride + x_bytes + row_bytes];
            // SAFETY: Destination row lies strictly within locked AHB bounds.
            let dst_row = unsafe {
                std::slice::from_raw_parts_mut(base.add(y * dst_stride_bytes + x_bytes), row_bytes)
            };
            if cpu_swizzle_rb {
                copy_swizzle_bgra_to_rgba_row(src_row, dst_row);
            } else {
                dst_row.copy_from_slice(src_row);
            }
        }
        row_start += chunk_rows;
    }
    Ok(())
}

fn pread_exact(
    fd: BorrowedFd<'_>,
    mut dst: &mut [u8],
    mut offset: u64,
) -> Result<(), ShmUploadError> {
    while !dst.is_empty() {
        let n = pread(fd, &mut *dst, offset)
            .map_err(|_| ShmUploadError::InvalidSource("shm pread failed"))?;
        if n == 0 {
            return Err(ShmUploadError::InvalidSource(
                "shm fd truncated below declared pool size",
            ));
        }
        dst = &mut dst[n..];
        offset += n as u64;
    }
    Ok(())
}

fn alloc_2d_id(inner: &mut StoreInner) -> u32 {
    loop {
        let id = inner.next_id;
        inner.next_id = inner.next_id.checked_add(1).unwrap_or(NATIVE_2D_ID_BASE);
        if !(NATIVE_2D_ID_BASE..VIDEO_FRAME_ID_BASE).contains(&inner.next_id) {
            inner.next_id = NATIVE_2D_ID_BASE;
        }
        if !inner.entries.contains_key(&id) {
            return id;
        }
    }
}

pub struct AcquiredLayerAhb {
    pub ahb: OwnedAhb,
    pub default_acquire_fence: Option<OwnedFd>,
    pub default_dataspace: Option<i32>,
}

/// Resolves any scene layer `cb_handle` (native 2D AHB, hardware-decoded video frame, or
/// headless gfxstream 3D `ColorBuffer`) into an owned `AHardwareBuffer` + optional video metadata.
pub fn acquire_layer_ahb(store: &Native2dStore, cb_handle: u32) -> Option<AcquiredLayerAhb> {
    if cb_handle == 0 {
        return None;
    }
    if is_video_frame_handle(cb_handle) {
        let (ahb, fence, dataspace, _) =
            store.video_frames.as_ref()?.acquire_ahb_meta(cb_handle)?;
        return Some(AcquiredLayerAhb {
            ahb,
            default_acquire_fence: fence,
            default_dataspace: Some(dataspace),
        });
    }
    let ahb = if is_native_2d_handle(cb_handle) {
        store.acquire_ahb(cb_handle)?
    } else {
        let ptr = bridge::acquire_ahb(cb_handle)?;
        // SAFETY: `bridge::acquire_ahb` returns a freshly `AHardwareBuffer_acquire`'d pointer.
        unsafe { OwnedAhb::from_raw(ptr) }
    };
    Some(AcquiredLayerAhb {
        ahb,
        default_acquire_fence: None,
        default_dataspace: None,
    })
}

/// Resolves any scene layer `cb_handle` into an owned `AHardwareBuffer` reference.
pub fn acquire_ahb_for_handle(store: &Native2dStore, cb_handle: u32) -> Option<OwnedAhb> {
    acquire_layer_ahb(store, cb_handle).map(|resolved| resolved.ahb)
}
