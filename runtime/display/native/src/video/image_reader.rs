//! Safe Rust wrapper over Android NDK API 26 `libmediandk.so` `AImageReader` and `AImage`
//! for zero-copy hardware video decode (`AHardwareBuffer` + hardware `acquire_fence` + NV12
//! plane extraction when CPU readback is explicitly requested).

use std::ffi::c_void;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rustix::io::{dup, pwrite};

use crate::presenter::ahb_2d::{
    AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY, AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE, ARect,
    OwnedAhb,
};

pub const AIMAGE_FORMAT_PRIVATE: i32 = 0x22;
pub const AIMAGE_FORMAT_YUV_420_888: i32 = 0x23;

const AHARDWAREBUFFER_USAGE_CPU_READ_RARELY: u64 = 2;
const AHARDWAREBUFFER_USAGE_CPU_READ_OFTEN: u64 = 3;
const AMEDIA_OK: i32 = 0;
const AMEDIA_IMGREADER_NO_BUFFER_AVAILABLE: i32 = -30001;

#[repr(C)]
pub struct AImageReader {
    _opaque: [u8; 0],
}

#[repr(C)]
pub struct AImage {
    _opaque: [u8; 0],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AImageReaderImageListener {
    context: *mut c_void,
    on_image_available: Option<unsafe extern "C" fn(*mut c_void, *mut AImageReader)>,
}

unsafe extern "C" {
    fn AImageReader_newWithUsage(
        width: i32,
        height: i32,
        format: i32,
        usage: u64,
        max_images: i32,
        reader: *mut *mut AImageReader,
    ) -> i32;
    fn AImageReader_delete(reader: *mut AImageReader);
    fn AImageReader_getWindow(reader: *mut AImageReader, window: *mut *mut c_void) -> i32;
    fn AImageReader_setImageListener(
        reader: *mut AImageReader,
        listener: *mut AImageReaderImageListener,
    ) -> i32;
    fn AImageReader_acquireNextImageAsync(
        reader: *mut AImageReader,
        image: *mut *mut AImage,
        acquire_fence_fd: *mut i32,
    ) -> i32;

    fn AImage_delete(image: *mut AImage);
    fn AImage_deleteAsync(image: *mut AImage, release_fence_fd: i32);
    fn AImage_getWidth(image: *const AImage, width: *mut i32) -> i32;
    fn AImage_getHeight(image: *const AImage, height: *mut i32) -> i32;
    fn AImage_getCropRect(image: *const AImage, out_rect: *mut ARect) -> i32;
    fn AImage_getHardwareBuffer(image: *const AImage, buffer: *mut *mut c_void) -> i32;
    fn AImage_getNumberOfPlanes(image: *const AImage, num_planes: *mut i32) -> i32;
    fn AImage_getPlaneData(
        image: *const AImage,
        plane_idx: i32,
        data: *mut *mut u8,
        data_length: *mut i32,
    ) -> i32;
    fn AImage_getPlaneRowStride(image: *const AImage, plane_idx: i32, row_stride: *mut i32) -> i32;
    fn AImage_getPlanePixelStride(
        image: *const AImage,
        plane_idx: i32,
        pixel_stride: *mut i32,
    ) -> i32;

    fn AHardwareBuffer_acquire(buffer: *mut c_void);
}

struct ListenerBox {
    on_available: Box<dyn Fn() + Send + Sync>,
}

/// Trampoline invoked by `libmediandk` on its internal binder/listener thread when a decoded
/// frame arrives in `AImageReader`.
///
/// # Safety
/// `context` must point to a live `ListenerBox` registered via `VideoImageReader::new` and
/// unregistered before drop.
unsafe extern "C" fn image_available_trampoline(context: *mut c_void, _reader: *mut AImageReader) {
    if context.is_null() {
        return;
    }
    // SAFETY: `context` stays valid until `AImageReader_setImageListener(reader, null)` in Drop.
    let listener = unsafe { &*context.cast::<ListenerBox>() };
    (listener.on_available)();
}

/// Owns an `AImageReader*` and its listener callback lifetime.
pub struct VideoImageReader {
    reader: NonNull<AImageReader>,
    listener_ctx: *mut ListenerBox,
    pub max_images: usize,
    pub cpu_readable: bool,
}

// SAFETY: `AImageReader` NDK entry points are internally synchronized across threads.
unsafe impl Send for VideoImageReader {}
// SAFETY: `AImageReader` NDK entry points are internally synchronized across threads.
unsafe impl Sync for VideoImageReader {}

impl VideoImageReader {
    pub fn new(
        width: i32,
        height: i32,
        max_images: usize,
        cpu_readable: bool,
        ten_bit: bool,
        on_available: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let clamped_w = width.max(16);
        let clamped_h = height.max(16);
        let clamped_pool = max_images.clamp(4, 32) as i32;
        let (format, usage) = if ten_bit {
            (
                AIMAGE_FORMAT_PRIVATE,
                AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE | AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY,
            )
        } else {
            let cpu_flag = if cpu_readable {
                AHARDWAREBUFFER_USAGE_CPU_READ_OFTEN
            } else {
                AHARDWAREBUFFER_USAGE_CPU_READ_RARELY
            };
            (
                AIMAGE_FORMAT_YUV_420_888,
                cpu_flag
                    | AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE
                    | AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY,
            )
        };

        let mut actual_pool = clamped_pool;
        let mut actual_format = format;
        let mut raw: *mut AImageReader = std::ptr::null_mut();
        // SAFETY: Valid output pointer and API 26+ `AImageReader_newWithUsage` arguments.
        let mut rc = unsafe {
            AImageReader_newWithUsage(clamped_w, clamped_h, format, usage, actual_pool, &mut raw)
        };
        if rc != AMEDIA_OK && actual_pool > 16 {
            actual_pool = 16;
            // SAFETY: Valid output pointer and API 26+ `AImageReader_newWithUsage` arguments.
            rc = unsafe {
                AImageReader_newWithUsage(
                    clamped_w,
                    clamped_h,
                    format,
                    usage,
                    actual_pool,
                    &mut raw,
                )
            };
        }
        if rc != AMEDIA_OK && !ten_bit {
            let fallback_fmt = if cpu_readable {
                AIMAGE_FORMAT_YUV_420_888
            } else {
                AIMAGE_FORMAT_PRIVATE
            };
            let fallback_usage = if cpu_readable {
                AHARDWAREBUFFER_USAGE_CPU_READ_OFTEN | AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE
            } else {
                AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE | AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY
            };
            // SAFETY: Valid output pointer and API 26+ `AImageReader_newWithUsage` arguments.
            rc = unsafe {
                AImageReader_newWithUsage(
                    clamped_w,
                    clamped_h,
                    fallback_fmt,
                    fallback_usage,
                    actual_pool,
                    &mut raw,
                )
            };
            if rc == AMEDIA_OK {
                actual_format = fallback_fmt;
            }
        }
        let reader = NonNull::new(raw).ok_or_else(|| {
            format!(
                "AImageReader_newWithUsage({clamped_w}x{clamped_h}, fmt={actual_format:#x}, pool={actual_pool}) failed (rc={rc})"
            )
        })?;

        let listener_ctx = Box::into_raw(Box::new(ListenerBox {
            on_available: Box::new(on_available),
        }));
        let mut listener = AImageReaderImageListener {
            context: listener_ctx.cast(),
            on_image_available: Some(image_available_trampoline),
        };
        // SAFETY: `reader` is live and `listener_ctx` remains valid until unregistered in Drop.
        let set_rc = unsafe { AImageReader_setImageListener(reader.as_ptr(), &mut listener) };
        if set_rc != AMEDIA_OK {
            // SAFETY: Cleaning up on error before returning.
            unsafe {
                AImageReader_delete(reader.as_ptr());
                drop(Box::from_raw(listener_ctx));
            }
            return Err(format!(
                "AImageReader_setImageListener failed (rc={set_rc})"
            ));
        }

        Ok(Self {
            reader,
            listener_ctx,
            max_images: actual_pool as usize,
            cpu_readable: actual_format == AIMAGE_FORMAT_YUV_420_888,
        })
    }

    /// Returns the unowned `ANativeWindow*` handle for `ANativeWindow_toSurface` (owned by reader).
    pub fn native_window_handle(&self) -> Result<u64, String> {
        let mut win: *mut c_void = std::ptr::null_mut();
        // SAFETY: `self.reader` is live and `win` is valid stack output storage.
        let rc = unsafe { AImageReader_getWindow(self.reader.as_ptr(), &mut win) };
        if rc != AMEDIA_OK || win.is_null() {
            return Err(format!("AImageReader_getWindow failed (rc={rc})"));
        }
        Ok(win as usize as u64)
    }

    /// Acquires the next available decoded `AImage` and its hardware `acquire_fence` without blocking.
    pub fn acquire_next_async(
        &self,
        dataspace: i32,
        in_flight: Arc<AtomicUsize>,
        on_freed: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Option<OwnedVideoImage>, String> {
        let mut raw_img: *mut AImage = std::ptr::null_mut();
        let mut fence_fd: i32 = -1;
        // SAFETY: `self.reader` is live and output pointers are valid.
        let rc = unsafe {
            AImageReader_acquireNextImageAsync(self.reader.as_ptr(), &mut raw_img, &mut fence_fd)
        };
        if rc == AMEDIA_IMGREADER_NO_BUFFER_AVAILABLE {
            return Ok(None);
        }
        if rc != AMEDIA_OK {
            if fence_fd >= 0 {
                // SAFETY: Closing leaked fence FD on error.
                unsafe { libc::close(fence_fd) };
            }
            return Err(format!(
                "AImageReader_acquireNextImageAsync failed (rc={rc})"
            ));
        }
        let image = NonNull::new(raw_img)
            .ok_or_else(|| "AImageReader_acquireNextImageAsync returned null image".to_string())?;
        let acquire_fence = if fence_fd >= 0 {
            // SAFETY: `AImageReader_acquireNextImageAsync` transfers ownership of `fence_fd`.
            Some(unsafe { OwnedFd::from_raw_fd(fence_fd) })
        } else {
            None
        };

        let mut ahb_ptr: *mut c_void = std::ptr::null_mut();
        // SAFETY: `image` is live; `AImage_getHardwareBuffer` returns a borrowed AHB pointer.
        let ahb_rc = unsafe { AImage_getHardwareBuffer(image.as_ptr(), &mut ahb_ptr) };
        let Some(ahb_nn) = NonNull::new(ahb_ptr).filter(|_| ahb_rc == AMEDIA_OK) else {
            // SAFETY: Closing acquired image on error.
            unsafe { AImage_delete(image.as_ptr()) };
            return Err(format!("AImage_getHardwareBuffer failed (rc={ahb_rc})"));
        };
        // SAFETY: Taking an owned ref on the AHB so `OwnedAhb` clones remain valid safely.
        unsafe { AHardwareBuffer_acquire(ahb_nn.as_ptr()) };
        // SAFETY: `ahb_nn` now has an owned ref from `AHardwareBuffer_acquire` above.
        let ahb = unsafe { OwnedAhb::from_raw(ahb_nn) };

        let mut w = 0i32;
        let mut h = 0i32;
        let mut crop = ARect::default();
        // SAFETY: Querying immutable image geometry while `image` is live.
        unsafe {
            let _ = AImage_getWidth(image.as_ptr(), &mut w);
            let _ = AImage_getHeight(image.as_ptr(), &mut h);
            if AImage_getCropRect(image.as_ptr(), &mut crop) != AMEDIA_OK
                || crop.right <= crop.left
                || crop.bottom <= crop.top
            {
                crop = ARect {
                    left: 0,
                    top: 0,
                    right: w.max(1),
                    bottom: h.max(1),
                };
            }
        }

        in_flight.fetch_add(1, Ordering::AcqRel);
        Ok(Some(OwnedVideoImage {
            image,
            ahb,
            acquire_fence: Mutex::new(acquire_fence),
            release_fence: Mutex::new(None),
            width: w.max(1),
            height: h.max(1),
            crop,
            dataspace,
            cpu_readable: self.cpu_readable,
            in_flight,
            on_freed,
        }))
    }
}

impl Drop for VideoImageReader {
    fn drop(&mut self) {
        let mut null_listener = AImageReaderImageListener {
            context: std::ptr::null_mut(),
            on_image_available: None,
        };
        // SAFETY: Clearing listener before deleting reader guarantees callback never runs on freed box.
        unsafe {
            let _ = AImageReader_setImageListener(self.reader.as_ptr(), &mut null_listener);
            AImageReader_delete(self.reader.as_ptr());
            drop(Box::from_raw(self.listener_ctx));
        }
    }
}

/// Hardware-decoded video frame backed by an `AImage` and its zero-copy `AHardwareBuffer`.
/// Dropping returns the buffer slot to `AImageReader` (with any recorded display release fence).
pub struct OwnedVideoImage {
    image: NonNull<AImage>,
    ahb: OwnedAhb,
    acquire_fence: Mutex<Option<OwnedFd>>,
    release_fence: Mutex<Option<OwnedFd>>,
    pub width: i32,
    pub height: i32,
    pub crop: ARect,
    pub dataspace: i32,
    pub cpu_readable: bool,
    in_flight: Arc<AtomicUsize>,
    on_freed: Arc<dyn Fn() + Send + Sync>,
}

// SAFETY: `AImage` pointer is exclusively released once in Drop after all Arc clones expire;
// `AHardwareBuffer` and Mutex-guarded fences are thread-safe.
unsafe impl Send for OwnedVideoImage {}
// SAFETY: Shared access only clones `AHardwareBuffer` refs, dups fences, or reads immutable planes.
unsafe impl Sync for OwnedVideoImage {}

impl OwnedVideoImage {
    pub fn clone_ahb(&self) -> OwnedAhb {
        self.ahb.clone_ref()
    }

    pub fn dup_acquire_fence(&self) -> Option<OwnedFd> {
        let guard = self.acquire_fence.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().and_then(|fd| dup(fd).ok())
    }

    pub fn record_release_fence(&self, fence: OwnedFd) {
        let mut guard = self.release_fence.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(fence);
    }

    /// Waits for `acquire_fence` (if present) and writes contiguous NV12 (`Y` + interleaved `UV`)
    /// into `dst_fd` for `V4L2_MEMORY_MMAP` or `vaGetImage` CPU consumers.
    /// Returns `(stride_y, stride_uv, uv_offset)`.
    pub fn copy_nv12_to_fd(&self, dst_fd: BorrowedFd<'_>) -> Result<(u32, u32, u32), String> {
        if !self.cpu_readable {
            return Err(
                "video frame was decoded in zero-copy PRIVATE mode (not CPU-readable)".into(),
            );
        }
        if let Some(fence) = self.dup_acquire_fence() {
            wait_sync_fd(fence.as_raw_fd(), 2_000);
        }

        let mut num_planes = 0i32;
        // SAFETY: `self.image` is live for the entire `&self` borrow.
        let rc = unsafe { AImage_getNumberOfPlanes(self.image.as_ptr(), &mut num_planes) };
        if rc != AMEDIA_OK || num_planes < 3 {
            return Err(format!(
                "AImage_getNumberOfPlanes failed (rc={rc}, planes={num_planes})"
            ));
        }

        let (y_ptr, y_len, y_row_stride, _) = self.plane_info(0)?;
        let (u_ptr, u_len, u_row_stride, u_px_stride) = self.plane_info(1)?;
        let (v_ptr, v_len, v_row_stride, v_px_stride) = self.plane_info(2)?;

        let crop_w = (self.crop.right - self.crop.left).max(1) as usize;
        let crop_h = (self.crop.bottom - self.crop.top).max(1) as usize;
        let crop_x = self.crop.left.max(0) as usize;
        let crop_y = self.crop.top.max(0) as usize;

        let stride = crop_w;
        let y_size = stride * crop_h;
        let uv_h = crop_h.div_ceil(2);
        let uv_w = crop_w.div_ceil(2);
        let uv_row_bytes = uv_w * 2;
        let mut nv12 = vec![0u8; y_size + uv_row_bytes * uv_h];

        // SAFETY: Plane slices come directly from `AImage_getPlaneData` with verified byte lengths.
        let y_src = unsafe { std::slice::from_raw_parts(y_ptr, y_len) };
        // SAFETY: Plane slices come directly from `AImage_getPlaneData` with verified byte lengths.
        let u_src = unsafe { std::slice::from_raw_parts(u_ptr, u_len) };
        // SAFETY: Plane slices come directly from `AImage_getPlaneData` with verified byte lengths.
        let v_src = unsafe { std::slice::from_raw_parts(v_ptr, v_len) };

        for row in 0..crop_h {
            let src_off = (crop_y + row) * y_row_stride + crop_x;
            let dst_off = row * stride;
            if src_off + crop_w <= y_src.len() {
                nv12[dst_off..dst_off + crop_w].copy_from_slice(&y_src[src_off..src_off + crop_w]);
            }
        }

        let chroma_x = crop_x / 2;
        let chroma_y = crop_y / 2;
        for row in 0..uv_h {
            let dst_row = y_size + row * uv_row_bytes;
            let u_row_off = (chroma_y + row) * u_row_stride;
            let v_row_off = (chroma_y + row) * v_row_stride;
            if u_px_stride == 2
                && v_px_stride == 2
                && u_ptr.wrapping_add(1) == v_ptr
                && u_row_off + chroma_x * 2 + uv_row_bytes <= u_src.len()
            {
                // Fast path: source is already semi-planar NV12 (interleaved UV).
                let s = u_row_off + chroma_x * 2;
                nv12[dst_row..dst_row + uv_row_bytes].copy_from_slice(&u_src[s..s + uv_row_bytes]);
            } else {
                for col in 0..uv_w {
                    let u_idx = u_row_off + (chroma_x + col) * u_px_stride;
                    let v_idx = v_row_off + (chroma_x + col) * v_px_stride;
                    if u_idx < u_src.len() && v_idx < v_src.len() {
                        nv12[dst_row + col * 2] = u_src[u_idx];
                        nv12[dst_row + col * 2 + 1] = v_src[v_idx];
                    }
                }
            }
        }

        let mut written = 0usize;
        while written < nv12.len() {
            let n = pwrite(dst_fd, &nv12[written..], written as u64)
                .map_err(|e| format!("pwrite NV12 to capture memfd: {e}"))?;
            if n == 0 {
                return Err("short pwrite to capture memfd".into());
            }
            written += n;
        }
        Ok((stride as u32, uv_row_bytes as u32, y_size as u32))
    }

    fn plane_info(&self, idx: i32) -> Result<(*const u8, usize, usize, usize), String> {
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut len = 0i32;
        let mut row_stride = 0i32;
        let mut px_stride = 0i32;
        // SAFETY: `self.image` is live and output pointers are valid stack storage.
        let rc_data = unsafe { AImage_getPlaneData(self.image.as_ptr(), idx, &mut ptr, &mut len) };
        // SAFETY: `self.image` is live and output pointers are valid stack storage.
        let rc_row = unsafe { AImage_getPlaneRowStride(self.image.as_ptr(), idx, &mut row_stride) };
        // SAFETY: `self.image` is live and output pointers are valid stack storage.
        let rc_px = unsafe { AImage_getPlanePixelStride(self.image.as_ptr(), idx, &mut px_stride) };
        if rc_data != AMEDIA_OK
            || rc_row != AMEDIA_OK
            || rc_px != AMEDIA_OK
            || ptr.is_null()
            || len <= 0
            || row_stride <= 0
            || px_stride <= 0
        {
            return Err(format!(
                "AImage plane[{idx}] query failed (rc={rc_data}/{rc_row}/{rc_px}, len={len})"
            ));
        }
        Ok((
            ptr.cast_const(),
            len as usize,
            row_stride as usize,
            px_stride as usize,
        ))
    }
}

impl Drop for OwnedVideoImage {
    fn drop(&mut self) {
        let rel = self
            .release_fence
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        // SAFETY: Releasing the sole owned `AImage*`, optionally passing an owned release fence FD.
        unsafe {
            match rel {
                Some(fd) => AImage_deleteAsync(self.image.as_ptr(), fd.into_raw_fd()),
                None => AImage_delete(self.image.as_ptr()),
            }
        }
        self.in_flight.fetch_sub(1, Ordering::AcqRel);
        (self.on_freed)();
    }
}

fn wait_sync_fd(fd: i32, timeout_ms: i32) {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: Valid single-element `pollfd` on stack.
    unsafe {
        let _ = libc::poll(&mut pfd, 1, timeout_ms);
    }
}
