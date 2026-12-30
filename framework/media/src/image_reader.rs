//! Generalized safe Rust wrapper over Android NDK `libmediandk.so` `AImageReader` / `AImage`
//! for both hardware camera capture (`CameraService`) and hardware video decode (`CodecService`).

use std::collections::HashMap;
use std::ffi::{c_int, c_void};
use std::io;
use std::os::fd::{AsFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use asl_libyuv::YuvPlane;
use asl_ndk_compat::ahb::OwnedAhb;
use ndk_sys::{
    AImage, AImage_delete, AImage_deleteAsync, AImage_getCropRect, AImage_getFormat,
    AImage_getHardwareBuffer, AImage_getHeight, AImage_getNumberOfPlanes, AImage_getPlaneData,
    AImage_getPlanePixelStride, AImage_getPlaneRowStride, AImage_getTimestamp, AImage_getWidth,
    AImageCropRect, AImageReader, AImageReader_ImageListener, AImageReader_acquireLatestImageAsync,
    AImageReader_acquireNextImageAsync, AImageReader_delete, AImageReader_getWindow,
    AImageReader_newWithUsage, AImageReader_setImageListener, ANativeWindow, media_status_t,
};
use rustix::io::fcntl_dupfd_cloexec;

use crate::sync_fence::{merge_fences_or_wait, poll_fence};
use asl_foundation::sync::lock_unpoison;

const FENCE_FALLBACK_TIMEOUT_MS: i32 = 2_000;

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

/// Trampoline invoked by `libmediandk` on its internal listener thread when a frame arrives.
///
/// # Safety
/// `context` is an opaque non-zero registry key registered by [`MediaImageReader`]; stale
/// callbacks racing with `Drop` safely observe a registry miss without dereferencing freed memory.
unsafe extern "C" fn image_available_trampoline(context: *mut c_void, _reader: *mut AImageReader) {
    let key = context as usize;
    if key == 0 {
        return;
    }
    let cb = lock_unpoison(listener_registry()).get(&key).cloned();
    if let Some(cb) = cb {
        cb();
    }
}

/// Creation parameters for [`MediaImageReader`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MediaImageReaderConfig {
    pub width: i32,
    pub height: i32,
    /// Android `AIMAGE_FORMAT_*` value (e.g. `AIMAGE_FORMAT_YUV_420_888` = `0x23`,
    /// `AIMAGE_FORMAT_PRIVATE` = `0x22`).
    pub format: i32,
    /// `AHARDWAREBUFFER_USAGE_*` bitmask.
    pub usage: u64,
    pub max_images: i32,
}

struct ImageReaderHandle {
    reader: NonNull<AImageReader>,
}

// SAFETY: `AImageReader` NDK entry points are internally synchronized across threads.
unsafe impl Send for ImageReaderHandle {}
// SAFETY: Shared references only invoke thread-safe NDK `AImageReader_*` entry points.
unsafe impl Sync for ImageReaderHandle {}

impl Drop for ImageReaderHandle {
    fn drop(&mut self) {
        // SAFETY: All `OwnedAImage` instances holding `Arc<ImageReaderHandle>` have already
        // called `AImage_delete`/`AImage_deleteAsync`, and `MediaImageReader::drop` has cleared
        // the image listener before this final reference drops.
        unsafe { AImageReader_delete(self.reader.as_ptr()) };
    }
}

/// Generalized RAII `AImageReader` owner with safe `listener_registry` ID anti-Drop-UAF guard.
pub struct MediaImageReader {
    handle: Arc<ImageReaderHandle>,
    listener_id: Option<usize>,
    config: MediaImageReaderConfig,
}

// SAFETY: `handle` is `Send + Sync` and `listener_id` is an opaque registry integer key.
unsafe impl Send for MediaImageReader {}
// SAFETY: Shared references only call thread-safe NDK `AImageReader_*` APIs.
unsafe impl Sync for MediaImageReader {}

impl MediaImageReader {
    /// Creates an `AImageReader` with `config` and attaches `on_available` via the global
    /// `listener_registry` ID table.
    pub fn new(
        config: MediaImageReaderConfig,
        on_available: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let mut reader = Self::create_raw(config)?;
        let listener_id = next_listener_id();
        lock_unpoison(listener_registry()).insert(listener_id, Arc::new(on_available));
        let mut listener = AImageReader_ImageListener {
            context: listener_id as *mut c_void,
            onImageAvailable: Some(image_available_trampoline),
        };
        // SAFETY: `reader.handle.reader` is live and `listener_id` is looked up safely in the map.
        let rc =
            unsafe { AImageReader_setImageListener(reader.handle.reader.as_ptr(), &mut listener) };
        if rc != media_status_t::AMEDIA_OK {
            lock_unpoison(listener_registry()).remove(&listener_id);
            return Err(format!(
                "AImageReader_setImageListener failed (rc={})",
                rc.0
            ));
        }
        reader.listener_id = Some(listener_id);
        Ok(reader)
    }

    /// Creates an `AImageReader` with `config` and no listener callback (polling mode).
    pub fn new_without_listener(config: MediaImageReaderConfig) -> Result<Self, String> {
        Self::create_raw(config)
    }

    fn create_raw(config: MediaImageReaderConfig) -> Result<Self, String> {
        if config.width <= 0 || config.height <= 0 || config.max_images <= 0 {
            return Err(format!(
                "invalid MediaImageReader config {}x{} max_images={}",
                config.width, config.height, config.max_images
            ));
        }
        let mut raw: *mut AImageReader = std::ptr::null_mut();
        // SAFETY: Output pointer is valid stack storage and arguments were validated above.
        let rc = unsafe {
            AImageReader_newWithUsage(
                config.width,
                config.height,
                config.format,
                config.usage,
                config.max_images,
                &mut raw,
            )
        };
        let reader = NonNull::new(raw)
            .filter(|_| rc == media_status_t::AMEDIA_OK)
            .ok_or_else(|| {
                format!(
                    "AImageReader_newWithUsage({}x{}, fmt={:#x}, usage={:#x}, max={}) failed (rc={})",
                    config.width, config.height, config.format, config.usage, config.max_images, rc.0
                )
            })?;
        Ok(Self {
            handle: Arc::new(ImageReaderHandle { reader }),
            listener_id: None,
            config,
        })
    }

    pub fn config(&self) -> MediaImageReaderConfig {
        self.config
    }

    /// Returns the borrowed producer `ANativeWindow*` owned by this `AImageReader`.
    pub fn window(&self) -> Result<NonNull<ANativeWindow>, String> {
        let mut win: *mut ANativeWindow = std::ptr::null_mut();
        // SAFETY: `self.handle.reader` is live and `win` is valid stack output storage.
        let rc = unsafe { AImageReader_getWindow(self.handle.reader.as_ptr(), &mut win) };
        NonNull::new(win)
            .filter(|_| rc == media_status_t::AMEDIA_OK)
            .ok_or_else(|| format!("AImageReader_getWindow failed (rc={})", rc.0))
    }

    /// Acquires the latest available `AImage` asynchronously, dropping older queued frames.
    /// Returns `Ok(None)` when no image is currently available.
    pub fn acquire_latest_image(&self) -> Result<Option<OwnedAImage>, String> {
        self.acquire_async(
            AImageReader_acquireLatestImageAsync,
            "acquireLatestImageAsync",
        )
    }

    /// Acquires the next queued `AImage` asynchronously in FIFO order.
    /// Returns `Ok(None)` when no image is currently available.
    pub fn acquire_next_image(&self) -> Result<Option<OwnedAImage>, String> {
        self.acquire_async(AImageReader_acquireNextImageAsync, "acquireNextImageAsync")
    }

    /// Discards all currently queued images from the BufferQueue and returns the number drained.
    pub fn drain_stale_images(&self) -> usize {
        let mut drained = 0usize;
        while let Ok(Some(mut img)) = self.acquire_next_image() {
            let acq = img.take_acquire_fence();
            img.delete_async(acq);
            drained += 1;
        }
        drained
    }

    fn acquire_async(
        &self,
        acquire_fn: unsafe extern "C" fn(
            *mut AImageReader,
            *mut *mut AImage,
            *mut c_int,
        ) -> media_status_t,
        label: &str,
    ) -> Result<Option<OwnedAImage>, String> {
        let mut raw_img: *mut AImage = std::ptr::null_mut();
        let mut fence_fd: c_int = -1;
        // SAFETY: `self.handle.reader` is live and output pointers are valid stack storage.
        let rc = unsafe { acquire_fn(self.handle.reader.as_ptr(), &mut raw_img, &mut fence_fd) };
        let acquire_fence = if fence_fd >= 0 {
            // SAFETY: `AImageReader_acquire*ImageAsync` transfers ownership of `fence_fd`.
            Some(unsafe { OwnedFd::from_raw_fd(fence_fd) })
        } else {
            None
        };
        if rc == media_status_t::AMEDIA_IMGREADER_NO_BUFFER_AVAILABLE {
            return Ok(None);
        }
        if rc != media_status_t::AMEDIA_OK {
            return Err(format!("AImageReader_{label} failed (rc={})", rc.0));
        }
        let image = NonNull::new(raw_img)
            .ok_or_else(|| format!("AImageReader_{label} returned null image"))?;
        Ok(Some(OwnedAImage {
            image,
            acquire_fence,
            release_fence: None,
            deleted: false,
            _reader: Arc::clone(&self.handle),
        }))
    }
}

impl Drop for MediaImageReader {
    fn drop(&mut self) {
        if let Some(id) = self.listener_id.take() {
            let mut null_listener = AImageReader_ImageListener {
                context: std::ptr::null_mut(),
                onImageAvailable: None,
            };
            // SAFETY: Clearing the listener prevents new callbacks while removing `id` guarantees
            // any concurrent in-flight callback sees a safe registry miss.
            unsafe {
                let _ =
                    AImageReader_setImageListener(self.handle.reader.as_ptr(), &mut null_listener);
            }
            lock_unpoison(listener_registry()).remove(&id);
        }
    }
}

/// RAII wrapper owning an acquired `AImage*` and holding an `Arc` keepalive on its parent
/// `AImageReader`.
pub struct OwnedAImage {
    image: NonNull<AImage>,
    acquire_fence: Option<OwnedFd>,
    release_fence: Option<OwnedFd>,
    deleted: bool,
    // Field drop order: `OwnedAImage::drop` runs BEFORE `_reader` drops, ensuring `AImage_delete*`
    // always completes before `AImageReader_delete`.
    _reader: Arc<ImageReaderHandle>,
}

// SAFETY: `AImage*` is uniquely owned by `OwnedAImage` and released once on `delete_async`/`Drop`.
unsafe impl Send for OwnedAImage {}

impl OwnedAImage {
    /// Returns a strong `+1` [`OwnedAhb`] referencing this image's backing `AHardwareBuffer`.
    pub fn hardware_buffer(&self) -> Result<OwnedAhb, String> {
        let mut raw_ahb: *mut ndk_sys::AHardwareBuffer = std::ptr::null_mut();
        // SAFETY: `self.image` is live; `AImage_getHardwareBuffer` returns a borrowed pointer.
        let rc = unsafe { AImage_getHardwareBuffer(self.image.as_ptr(), &mut raw_ahb) };
        let nn = NonNull::new(raw_ahb)
            .filter(|_| rc == media_status_t::AMEDIA_OK)
            .ok_or_else(|| format!("AImage_getHardwareBuffer failed (rc={})", rc.0))?;
        // SAFETY: `nn` is borrowed from live `self.image`; `acquire_from_borrowed` takes a `+1` ref.
        Ok(unsafe { OwnedAhb::acquire_from_borrowed(nn) })
    }

    /// Borrows this image's hardware `acquire_fence`, if any.
    pub fn acquire_fence(&self) -> Option<BorrowedFd<'_>> {
        self.acquire_fence.as_ref().map(AsFd::as_fd)
    }

    /// Takes ownership of this image's hardware `acquire_fence`, leaving `None`.
    pub fn take_acquire_fence(&mut self) -> Option<OwnedFd> {
        self.acquire_fence.take()
    }

    /// Duplicates this image's hardware `acquire_fence` with `FD_CLOEXEC`.
    pub fn try_dup_acquire_fence(&self) -> io::Result<Option<OwnedFd>> {
        match self.acquire_fence.as_ref() {
            Some(fd) => fcntl_dupfd_cloexec(fd, 0)
                .map(Some)
                .map_err(io::Error::from),
            None => Ok(None),
        }
    }

    /// Duplicates this image's hardware `acquire_fence` with `FD_CLOEXEC`.
    /// On duplication failure (e.g. `EMFILE`), logs a warning and waits on the original fence
    /// before returning `None` so callers never observe an unsynchronized buffer.
    pub fn dup_acquire_fence(&self) -> Option<OwnedFd> {
        match self.try_dup_acquire_fence() {
            Ok(fd) => fd,
            Err(err) => {
                log::warn!("dup_acquire_fence failed ({err}); waiting on original fence");
                if let Some(fd) = self.acquire_fence.as_ref() {
                    let _ = poll_fence(fd.as_fd(), FENCE_FALLBACK_TIMEOUT_MS);
                }
                None
            }
        }
    }

    /// Returns the image presentation/capture timestamp in nanoseconds (`AImage_getTimestamp`).
    pub fn timestamp_ns(&self) -> Result<i64, String> {
        let mut ts: i64 = 0;
        // SAFETY: `self.image` is live and `ts` is valid stack storage.
        let rc = unsafe { AImage_getTimestamp(self.image.as_ptr(), &mut ts) };
        if rc != media_status_t::AMEDIA_OK {
            return Err(format!("AImage_getTimestamp failed (rc={})", rc.0));
        }
        Ok(ts)
    }

    pub fn width(&self) -> Result<i32, String> {
        let mut w: i32 = 0;
        // SAFETY: `self.image` is live and `w` is valid stack storage.
        let rc = unsafe { AImage_getWidth(self.image.as_ptr(), &mut w) };
        if rc != media_status_t::AMEDIA_OK {
            return Err(format!("AImage_getWidth failed (rc={})", rc.0));
        }
        Ok(w)
    }

    pub fn height(&self) -> Result<i32, String> {
        let mut h: i32 = 0;
        // SAFETY: `self.image` is live and `h` is valid stack storage.
        let rc = unsafe { AImage_getHeight(self.image.as_ptr(), &mut h) };
        if rc != media_status_t::AMEDIA_OK {
            return Err(format!("AImage_getHeight failed (rc={})", rc.0));
        }
        Ok(h)
    }

    pub fn format(&self) -> Result<i32, String> {
        let mut fmt: i32 = 0;
        // SAFETY: `self.image` is live and `fmt` is valid stack storage.
        let rc = unsafe { AImage_getFormat(self.image.as_ptr(), &mut fmt) };
        if rc != media_status_t::AMEDIA_OK {
            return Err(format!("AImage_getFormat failed (rc={})", rc.0));
        }
        Ok(fmt)
    }

    /// Returns the active crop rectangle `[left, top, right, bottom]` (`AImage_getCropRect`),
    /// falling back to `[0, 0, width, height]` if the reported crop rectangle is empty.
    pub fn crop_rect(&self) -> Result<[i32; 4], String> {
        let mut rect = AImageCropRect {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: `self.image` is live and `rect` is valid stack storage.
        let rc = unsafe { AImage_getCropRect(self.image.as_ptr(), &mut rect) };
        if rc == media_status_t::AMEDIA_OK && rect.right > rect.left && rect.bottom > rect.top {
            return Ok([rect.left, rect.top, rect.right, rect.bottom]);
        }
        let w = self.width()?;
        let h = self.height()?;
        Ok([0, 0, w, h])
    }

    pub fn number_of_planes(&self) -> Result<i32, String> {
        let mut count: i32 = 0;
        // SAFETY: `self.image` is live and `count` is valid stack storage.
        let rc = unsafe { AImage_getNumberOfPlanes(self.image.as_ptr(), &mut count) };
        if rc != media_status_t::AMEDIA_OK {
            return Err(format!("AImage_getNumberOfPlanes failed (rc={})", rc.0));
        }
        Ok(count)
    }

    /// Queries raw CPU plane metadata matching [`asl_libyuv::YuvPlane`] for `plane_idx`.
    /// Returned pointer remains valid only while `self` is alive.
    pub fn plane_info(&self, plane_idx: i32) -> Result<YuvPlane, String> {
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut len: i32 = 0;
        let mut row_stride: i32 = 0;
        let mut pixel_stride: i32 = 0;
        // SAFETY: `self.image` is live and output pointers are valid stack storage.
        let rc_data =
            unsafe { AImage_getPlaneData(self.image.as_ptr(), plane_idx, &mut ptr, &mut len) };
        // SAFETY: `self.image` is live and output pointers are valid stack storage.
        let rc_row =
            unsafe { AImage_getPlaneRowStride(self.image.as_ptr(), plane_idx, &mut row_stride) };
        // SAFETY: `self.image` is live and output pointers are valid stack storage.
        let rc_px = unsafe {
            AImage_getPlanePixelStride(self.image.as_ptr(), plane_idx, &mut pixel_stride)
        };
        if rc_data != media_status_t::AMEDIA_OK
            || rc_row != media_status_t::AMEDIA_OK
            || rc_px != media_status_t::AMEDIA_OK
            || ptr.is_null()
            || len <= 0
            || row_stride <= 0
            || pixel_stride <= 0
        {
            return Err(format!(
                "AImage plane[{plane_idx}] query failed (rc={}/{}/{}, len={len}, row={row_stride}, px={pixel_stride})",
                rc_data.0, rc_row.0, rc_px.0
            ));
        }
        Ok(YuvPlane {
            ptr: ptr.cast_const(),
            len: len as usize,
            row_stride: row_stride as usize,
            pixel_stride: pixel_stride as usize,
        })
    }

    /// Records a release fence to pass to `AImage_deleteAsync` on drop (merging with any
    /// previously recorded release fence via `SYNC_IOC_MERGE`).
    pub fn record_release_fence(&mut self, fence: OwnedFd) {
        self.release_fence = Some(match self.release_fence.take() {
            Some(prev) => merge_fences_or_wait(prev, fence, FENCE_FALLBACK_TIMEOUT_MS),
            None => fence,
        });
    }

    /// Releases this `AImage` back to `AImageReader` with an optional hardware `release_fence`
    /// (`AImage_deleteAsync`, or `AImage_delete` if no release fence is present).
    pub fn delete_async(mut self, release_fence: Option<OwnedFd>) {
        if let Some(fence) = release_fence {
            self.record_release_fence(fence);
        }
        self.release_now();
    }

    fn release_now(&mut self) {
        if self.deleted {
            return;
        }
        self.deleted = true;
        // SAFETY: Sole owner releasing `self.image` once; optional fence transfers ownership to NDK.
        unsafe {
            match self.release_fence.take() {
                Some(fd) => AImage_deleteAsync(self.image.as_ptr(), fd.into_raw_fd()),
                None => AImage_delete(self.image.as_ptr()),
            }
        }
    }
}

impl Drop for OwnedAImage {
    fn drop(&mut self) {
        self.release_now();
    }
}
