//! Safe Rust wrapper over Android NDK `libmediandk.so` `AImageReader` and `AImage`
//! for zero-copy hardware video decode (`AHardwareBuffer` + hardware `acquire_fence` + NV12
//! plane extraction when CPU readback is explicitly requested).

use std::collections::HashMap;
use std::ffi::c_void;
use std::os::fd::{AsFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use ndk::hardware_buffer::{HardwareBuffer, HardwareBufferUsage};
use ndk::media::image_reader::ImageFormat;
use ndk_sys::{
    AImage, AImage_delete, AImage_deleteAsync, AImage_getCropRect, AImage_getHardwareBuffer,
    AImage_getHeight, AImage_getNumberOfPlanes, AImage_getPlaneData, AImage_getPlanePixelStride,
    AImage_getPlaneRowStride, AImage_getWidth, AImageReader, AImageReader_ImageListener,
    AImageReader_acquireNextImageAsync, AImageReader_delete, AImageReader_getWindow,
    AImageReader_newWithUsage, AImageReader_setImageListener, media_status_t,
};
use rustix::io::{Errno, fcntl_dupfd_cloexec, pwrite};

use crate::libyuv::{YuvPlane, android420_to_nv12};
use crate::pixel::PixelRect;
use crate::presenter::ahb_2d::{ARect, OwnedAhb};

type ListenerCallback = Arc<dyn Fn() + Send + Sync>;

fn listener_registry() -> &'static Mutex<HashMap<usize, ListenerCallback>> {
    static REGISTRY: OnceLock<Mutex<HashMap<usize, ListenerCallback>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn next_listener_id() -> usize {
    static NEXT_ID: AtomicUsize = AtomicUsize::new(1);
    loop {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

/// Trampoline invoked by `libmediandk` on its internal binder/listener thread when a decoded
/// frame arrives in `AImageReader`.
///
/// # Safety
/// `context` is an opaque non-zero registry key registered via `VideoImageReader::new`; stale
/// callbacks racing with `Drop` safely miss the registry without dereferencing freed memory.
unsafe extern "C" fn image_available_trampoline(context: *mut c_void, _reader: *mut AImageReader) {
    let key = context as usize;
    if key == 0 {
        return;
    }
    let cb = listener_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
        .cloned();
    if let Some(cb) = cb {
        cb();
    }
}

struct ImageReaderHandle {
    reader: NonNull<AImageReader>,
}

// SAFETY: `AImageReader` NDK entry points are internally synchronized across threads.
unsafe impl Send for ImageReaderHandle {}
// SAFETY: `AImageReader` NDK entry points are internally synchronized across threads.
unsafe impl Sync for ImageReaderHandle {}

impl Drop for ImageReaderHandle {
    fn drop(&mut self) {
        // SAFETY: All `OwnedVideoImage` instances holding `Arc<ImageReaderHandle>` have already
        // run `AImage_delete`/`AImage_deleteAsync`, and `VideoImageReader::drop` has cleared the
        // image listener before this final reference drops.
        unsafe { AImageReader_delete(self.reader.as_ptr()) };
    }
}

/// Owns an `AImageReader*` and its listener registration.
pub struct VideoImageReader {
    handle: Arc<ImageReaderHandle>,
    listener_id: usize,
    pub max_images: usize,
    pub cpu_readable: bool,
}

// SAFETY: `handle` is `Send + Sync` and `listener_id` is an opaque integer key.
unsafe impl Send for VideoImageReader {}
// SAFETY: Shared access only invokes thread-safe NDK `AImageReader_*` entry points.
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
                ImageFormat::PRIVATE,
                HardwareBufferUsage::GPU_SAMPLED_IMAGE | HardwareBufferUsage::COMPOSER_OVERLAY,
            )
        } else {
            let cpu_flag = if cpu_readable {
                HardwareBufferUsage::CPU_READ_OFTEN
            } else {
                HardwareBufferUsage::CPU_READ_RARELY
            };
            (
                ImageFormat::YUV_420_888,
                cpu_flag
                    | HardwareBufferUsage::GPU_SAMPLED_IMAGE
                    | HardwareBufferUsage::COMPOSER_OVERLAY,
            )
        };

        let mut actual_pool = clamped_pool;
        let mut actual_format = format;
        let mut raw: *mut AImageReader = std::ptr::null_mut();
        // SAFETY: Valid output pointer and `AImageReader_newWithUsage` arguments.
        let mut rc = unsafe {
            AImageReader_newWithUsage(
                clamped_w,
                clamped_h,
                i32::from(format),
                usage.bits(),
                actual_pool,
                &mut raw,
            )
        };
        if rc != media_status_t::AMEDIA_OK && actual_pool > 16 {
            actual_pool = 16;
            // SAFETY: Valid output pointer and `AImageReader_newWithUsage` arguments.
            rc = unsafe {
                AImageReader_newWithUsage(
                    clamped_w,
                    clamped_h,
                    i32::from(format),
                    usage.bits(),
                    actual_pool,
                    &mut raw,
                )
            };
        }
        if rc != media_status_t::AMEDIA_OK && !ten_bit {
            let fallback_fmt = if cpu_readable {
                ImageFormat::YUV_420_888
            } else {
                ImageFormat::PRIVATE
            };
            let fallback_usage = if cpu_readable {
                HardwareBufferUsage::CPU_READ_OFTEN | HardwareBufferUsage::GPU_SAMPLED_IMAGE
            } else {
                HardwareBufferUsage::GPU_SAMPLED_IMAGE | HardwareBufferUsage::COMPOSER_OVERLAY
            };
            // SAFETY: Valid output pointer and `AImageReader_newWithUsage` arguments.
            rc = unsafe {
                AImageReader_newWithUsage(
                    clamped_w,
                    clamped_h,
                    i32::from(fallback_fmt),
                    fallback_usage.bits(),
                    actual_pool,
                    &mut raw,
                )
            };
            if rc == media_status_t::AMEDIA_OK {
                actual_format = fallback_fmt;
            }
        }
        let reader = NonNull::new(raw).ok_or_else(|| {
            format!(
                "AImageReader_newWithUsage({clamped_w}x{clamped_h}, fmt={:#x}, pool={actual_pool}) failed (rc={})",
                i32::from(actual_format),
                rc.0
            )
        })?;
        let handle = Arc::new(ImageReaderHandle { reader });

        let listener_id = next_listener_id();
        listener_registry()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(listener_id, Arc::new(on_available));
        let mut listener = AImageReader_ImageListener {
            context: listener_id as *mut c_void,
            onImageAvailable: Some(image_available_trampoline),
        };
        // SAFETY: `handle.reader` is live and `listener_id` is looked up safely in the global map.
        let set_rc =
            unsafe { AImageReader_setImageListener(handle.reader.as_ptr(), &mut listener) };
        if set_rc != media_status_t::AMEDIA_OK {
            listener_registry()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&listener_id);
            return Err(format!(
                "AImageReader_setImageListener failed (rc={})",
                set_rc.0
            ));
        }

        Ok(Self {
            handle,
            listener_id,
            max_images: actual_pool as usize,
            cpu_readable: actual_format == ImageFormat::YUV_420_888,
        })
    }

    /// Returns the unowned `ANativeWindow*` handle for `ANativeWindow_toSurface` (owned by reader).
    pub fn native_window_handle(&self) -> Result<u64, String> {
        let mut win: *mut ndk_sys::ANativeWindow = std::ptr::null_mut();
        // SAFETY: `self.handle.reader` is live and `win` is valid stack output storage.
        let rc = unsafe { AImageReader_getWindow(self.handle.reader.as_ptr(), &mut win) };
        if rc != media_status_t::AMEDIA_OK || win.is_null() {
            return Err(format!("AImageReader_getWindow failed (rc={})", rc.0));
        }
        Ok(win as usize as u64)
    }

    /// Discards any already-rendered images sitting in `AImageReader`'s BufferQueue (for example
    /// after `MediaCodec.flush()` on seek) so they cannot misalign subsequent `awaiting_images`.
    pub fn drain_stale_images(&self) -> usize {
        let mut drained = 0usize;
        loop {
            let mut raw_img: *mut AImage = std::ptr::null_mut();
            let mut fence_fd: i32 = -1;
            // SAFETY: `self.handle.reader` is live and output pointers are valid.
            let rc = unsafe {
                AImageReader_acquireNextImageAsync(
                    self.handle.reader.as_ptr(),
                    &mut raw_img,
                    &mut fence_fd,
                )
            };
            let fence = if fence_fd >= 0 {
                // SAFETY: `AImageReader_acquireNextImageAsync` transfers ownership of `fence_fd`.
                Some(unsafe { OwnedFd::from_raw_fd(fence_fd) })
            } else {
                None
            };
            if rc != media_status_t::AMEDIA_OK {
                break;
            }
            if !raw_img.is_null() {
                // SAFETY: Releasing stale acquired `AImage*`, returning its acquire fence if any.
                unsafe {
                    match fence {
                        Some(fd) => AImage_deleteAsync(raw_img, fd.into_raw_fd()),
                        None => AImage_delete(raw_img),
                    }
                }
                drained += 1;
            }
        }
        drained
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
        // SAFETY: `self.handle.reader` is live and output pointers are valid.
        let rc = unsafe {
            AImageReader_acquireNextImageAsync(
                self.handle.reader.as_ptr(),
                &mut raw_img,
                &mut fence_fd,
            )
        };
        let acquire_fence = if fence_fd >= 0 {
            // SAFETY: `AImageReader_acquireNextImageAsync` transfers ownership of `fence_fd`.
            Some(unsafe { OwnedFd::from_raw_fd(fence_fd) })
        } else {
            None
        };
        if rc == media_status_t::AMEDIA_IMGREADER_NO_BUFFER_AVAILABLE {
            return Ok(None);
        }
        if rc != media_status_t::AMEDIA_OK {
            return Err(format!(
                "AImageReader_acquireNextImageAsync failed (rc={})",
                rc.0
            ));
        }
        let image = NonNull::new(raw_img)
            .ok_or_else(|| "AImageReader_acquireNextImageAsync returned null image".to_string())?;

        let mut ahb_ptr: *mut ndk_sys::AHardwareBuffer = std::ptr::null_mut();
        // SAFETY: `image` is live; `AImage_getHardwareBuffer` returns a borrowed AHB pointer.
        let ahb_rc = unsafe { AImage_getHardwareBuffer(image.as_ptr(), &mut ahb_ptr) };
        let Some(ahb_nn) = NonNull::new(ahb_ptr).filter(|_| ahb_rc == media_status_t::AMEDIA_OK)
        else {
            // SAFETY: Closing acquired image on error.
            unsafe { AImage_delete(image.as_ptr()) };
            return Err(format!("AImage_getHardwareBuffer failed (rc={})", ahb_rc.0));
        };
        // SAFETY: `ahb_nn` is borrowed from the live `image`; `acquire()` creates an owned ref.
        let ahb = OwnedAhb::from_ref(unsafe { HardwareBuffer::from_ptr(ahb_nn) }.acquire());

        let mut w = 0i32;
        let mut h = 0i32;
        let mut crop = ndk_sys::AImageCropRect {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: Querying immutable image geometry while `image` is live.
        let resolved_crop = unsafe {
            let _ = AImage_getWidth(image.as_ptr(), &mut w);
            let _ = AImage_getHeight(image.as_ptr(), &mut h);
            if AImage_getCropRect(image.as_ptr(), &mut crop) == media_status_t::AMEDIA_OK
                && crop.right > crop.left
                && crop.bottom > crop.top
            {
                ARect {
                    left: crop.left,
                    top: crop.top,
                    right: crop.right,
                    bottom: crop.bottom,
                }
            } else {
                ARect {
                    left: 0,
                    top: 0,
                    right: w.max(1),
                    bottom: h.max(1),
                }
            }
        };

        in_flight.fetch_add(1, Ordering::AcqRel);
        Ok(Some(OwnedVideoImage {
            image,
            ahb,
            acquire_fence,
            release_fence: Mutex::new(None),
            width: w.max(1),
            height: h.max(1),
            crop: resolved_crop,
            dataspace,
            cpu_readable: self.cpu_readable,
            in_flight,
            on_freed,
            _reader: Arc::clone(&self.handle),
        }))
    }
}

impl Drop for VideoImageReader {
    fn drop(&mut self) {
        let mut null_listener = AImageReader_ImageListener {
            context: std::ptr::null_mut(),
            onImageAvailable: None,
        };
        // SAFETY: Clearing the listener prevents future callbacks while removing the key ensures
        // any concurrent in-flight `libmediandk` callback safely observes a registry miss.
        unsafe {
            let _ = AImageReader_setImageListener(self.handle.reader.as_ptr(), &mut null_listener);
        }
        listener_registry()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.listener_id);
    }
}

/// Hardware-decoded video frame backed by an `AImage` and its zero-copy `AHardwareBuffer`.
/// Dropping returns the buffer slot to `AImageReader` (with any recorded display release fence).
pub struct OwnedVideoImage {
    image: NonNull<AImage>,
    ahb: OwnedAhb,
    acquire_fence: Option<OwnedFd>,
    release_fence: Mutex<Option<OwnedFd>>,
    pub width: i32,
    pub height: i32,
    pub crop: ARect,
    pub dataspace: i32,
    pub cpu_readable: bool,
    in_flight: Arc<AtomicUsize>,
    on_freed: Arc<dyn Fn() + Send + Sync>,
    // Dropped after `OwnedVideoImage::drop` calls `AImage_delete*`, keeping `AImageReader*` live.
    _reader: Arc<ImageReaderHandle>,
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
        self.acquire_fence
            .as_ref()
            .and_then(|fd| fcntl_dupfd_cloexec(fd, 0).ok())
    }

    pub fn record_release_fence(&self, fence: OwnedFd) {
        let mut guard = self
            .release_fence
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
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
            wait_sync_fd(fence.as_fd(), 2_000);
        }

        let mut num_planes = 0i32;
        // SAFETY: `self.image` is live for the entire `&self` borrow.
        let rc = unsafe { AImage_getNumberOfPlanes(self.image.as_ptr(), &mut num_planes) };
        if rc != media_status_t::AMEDIA_OK || num_planes < 3 {
            return Err(format!(
                "AImage_getNumberOfPlanes failed (rc={}, planes={num_planes})",
                rc.0
            ));
        }

        let y_plane = self.plane_info(0)?;
        let u_plane = self.plane_info(1)?;
        let v_plane = self.plane_info(2)?;

        let crop = PixelRect {
            x: self.crop.left.max(0) as usize,
            y: self.crop.top.max(0) as usize,
            width: (self.crop.right - self.crop.left).max(1) as usize,
            height: (self.crop.bottom - self.crop.top).max(1) as usize,
        };

        let stride = crop.width;
        let y_size = stride * crop.height;
        let uv_h = crop.height.div_ceil(2);
        let uv_w = crop.width.div_ceil(2);
        let uv_row_bytes = uv_w * 2;
        let mut nv12 = vec![0u8; y_size + uv_row_bytes * uv_h];

        // SAFETY: Plane pointers and lengths come from the live `self.image` and remain valid until
        // `Drop`; Android `YUV_420_888` semi-planar chroma planes share one backing buffer.
        unsafe {
            android420_to_nv12(y_plane, u_plane, v_plane, crop, &mut nv12)?;
        }

        let mut written = 0usize;
        while written < nv12.len() {
            let n = match pwrite(dst_fd, &nv12[written..], written as u64) {
                Ok(n) => n,
                Err(Errno::INTR) => continue,
                Err(e) => return Err(format!("pwrite NV12 to capture memfd: {e}")),
            };
            if n == 0 {
                return Err("short pwrite to capture memfd".into());
            }
            written += n;
        }
        Ok((stride as u32, uv_row_bytes as u32, y_size as u32))
    }

    fn plane_info(&self, idx: i32) -> Result<YuvPlane, String> {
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
        if rc_data != media_status_t::AMEDIA_OK
            || rc_row != media_status_t::AMEDIA_OK
            || rc_px != media_status_t::AMEDIA_OK
            || ptr.is_null()
            || len <= 0
            || row_stride <= 0
            || px_stride <= 0
        {
            return Err(format!(
                "AImage plane[{idx}] query failed (rc={}/{}/{}, len={len})",
                rc_data.0, rc_row.0, rc_px.0
            ));
        }
        Ok(YuvPlane {
            ptr: ptr.cast_const(),
            len: len as usize,
            row_stride: row_stride as usize,
            pixel_stride: px_stride as usize,
        })
    }
}

impl Drop for OwnedVideoImage {
    fn drop(&mut self) {
        let rel = self
            .release_fence
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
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

fn wait_sync_fd(fd: BorrowedFd<'_>, timeout_ms: u64) {
    let mut pfds = [rustix::event::PollFd::new(
        &fd,
        rustix::event::PollFlags::IN,
    )];
    let timeout = rustix::event::Timespec {
        tv_sec: (timeout_ms / 1_000) as _,
        tv_nsec: ((timeout_ms % 1_000) * 1_000_000) as _,
    };
    let _ = rustix::event::poll(&mut pfds, Some(&timeout));
}
