//! Native `AHardwareBuffer` (API 26+) backing store for 2D `wl_shm` and cursor surfaces, plus
//! unified RAII `OwnedAhb` resolution across native 2D handles and headless gfxstream 3D handles.

use std::collections::HashMap;
use std::ffi::c_void;
use std::os::fd::OwnedFd;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};

use crate::bridge;
use crate::pixel::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888,
};
use crate::video::store::{VIDEO_FRAME_ID_BASE, VideoFrameStore, is_video_frame_handle};

/// Disjoint handle space above Kumquat 3D resource IDs (`0x4000_0000..0x7fff_ffff`).
pub const NATIVE_2D_ID_BASE: u32 = 0x8000_0000;

pub const AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM: u32 = 1;
pub const AHARDWAREBUFFER_FORMAT_R8G8B8X8_UNORM: u32 = 2;

pub const AHARDWAREBUFFER_USAGE_CPU_WRITE_OFTEN: u64 = 3 << 4;
pub const AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE: u64 = 1 << 8;
pub const AHARDWAREBUFFER_USAGE_GPU_FRAMEBUFFER: u64 = 1 << 9;
pub const AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY: u64 = 1 << 11;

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
    width: i32,
    height: i32,
    stride_px: usize,
}

struct StoreInner {
    next_id: u32,
    entries: HashMap<u32, Native2dEntry>,
}

/// Thread-safe native `AHardwareBuffer` store for host-managed 2D `wl_shm` and cursor layers,
/// optionally attached to `VideoFrameStore` for zero-copy hardware-decoded video frames.
pub struct Native2dStore {
    inner: Mutex<StoreInner>,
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
            video_frames: None,
        }
    }

    pub fn with_video_frames(video_frames: Arc<VideoFrameStore>) -> Self {
        Self {
            inner: Mutex::new(StoreInner {
                next_id: NATIVE_2D_ID_BASE,
                entries: HashMap::new(),
            }),
            video_frames: Some(video_frames),
        }
    }

    pub fn create(&self, width: i32, height: i32, drm_fourcc: u32) -> Option<u32> {
        if width <= 0 || height <= 0 {
            return None;
        }
        let format = match drm_fourcc {
            DRM_FORMAT_XBGR8888 | DRM_FORMAT_XRGB8888 => AHARDWAREBUFFER_FORMAT_R8G8B8X8_UNORM,
            DRM_FORMAT_ABGR8888 | DRM_FORMAT_ARGB8888 => AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM,
            _ => return None,
        };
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
                width,
                height,
                stride_px,
            },
        );
        Some(id)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &self,
        handle: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        _drm_fourcc: u32,
        pixels: &[u8],
    ) -> Result<(), String> {
        if x < 0 || y < 0 || width <= 0 || height <= 0 {
            return Err(format!("invalid 2D AHB rect ({x},{y} {width}x{height})"));
        }
        let row_bytes = (width as usize)
            .checked_mul(4)
            .ok_or_else(|| format!("2D AHB row overflow ({width})"))?;
        let needed = row_bytes
            .checked_mul(height as usize)
            .ok_or_else(|| format!("2D AHB size overflow ({width}x{height})"))?;
        if pixels.len() < needed {
            return Err(format!(
                "2D AHB update too small for handle={handle}: {} < {needed}",
                pixels.len()
            ));
        }

        let (ahb, stride_px) = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(entry) = guard.entries.get(&handle) else {
                return Err(format!("unknown 2D AHB handle {handle}"));
            };
            if x + width > entry.width || y + height > entry.height {
                return Err(format!(
                    "2D AHB rect ({x},{y} {width}x{height}) exceeds {}x{}",
                    entry.width, entry.height
                ));
            }
            (entry.ahb.clone_ref(), entry.stride_px)
        };

        let rect = ARect {
            left: x,
            top: y,
            right: x + width,
            bottom: y + height,
        };
        let mut vaddr: *mut c_void = std::ptr::null_mut();
        // SAFETY: `ahb` is a live owned `AHardwareBuffer` allocated with `CPU_WRITE_OFTEN`.
        let rc = unsafe {
            AHardwareBuffer_lock(
                ahb.as_ptr(),
                AHARDWAREBUFFER_USAGE_CPU_WRITE_OFTEN,
                -1,
                &rect,
                &mut vaddr,
            )
        };
        if rc != 0 || vaddr.is_null() {
            return Err(format!(
                "AHardwareBuffer_lock(handle={handle}, {x},{y} {width}x{height}) failed (rc={rc})"
            ));
        }

        let dst_stride_bytes = stride_px * 4;
        let x_bytes = (x as usize) * 4;
        let base = vaddr.cast::<u8>();
        for row in 0..(height as usize) {
            let src_off = row * row_bytes;
            let dst_off = ((y as usize) + row) * dst_stride_bytes + x_bytes;
            // SAFETY: `AHardwareBuffer_lock` maps `[0..height * stride_px * 4]` writable bytes;
            // bounds `x + width <= entry.width <= stride_px` and `y + height <= entry.height` are checked above.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    pixels.as_ptr().add(src_off),
                    base.add(dst_off),
                    row_bytes,
                );
            }
        }

        // SAFETY: Balancing the successful `AHardwareBuffer_lock` on the same live `ahb`.
        let unlock_rc = unsafe { AHardwareBuffer_unlock(ahb.as_ptr(), std::ptr::null_mut()) };
        if unlock_rc != 0 {
            return Err(format!(
                "AHardwareBuffer_unlock(handle={handle}) failed (rc={unlock_rc})"
            ));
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
