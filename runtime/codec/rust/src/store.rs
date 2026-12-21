//! Shared refcounted frame store (`0xC000_0000..=0xFFFF_FFFF`) and cross-process AHB lease
//! keepalive broker for decoded `OwnedAImage` frames.
//!
//! Keeps each acquired `AImage` alive across local `/dev/video32 -> /dev/video33` 0-hop blits,
//! CPU NV12 readbacks, and cross-process `AhbPoolSender` leases until every consumer finishes and
//! merges its hardware release fence into `AImage_deleteAsync`.

use std::collections::HashMap;
use std::io;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

#[cfg(target_os = "android")]
use asl_libyuv::CropRect;
use asl_media::ahb_pool::{AhbFrameMeta, AhbLeaseRequest, AhbPoolSender, AhbTransport};
#[cfg(target_os = "android")]
use asl_media::image_reader::OwnedAImage;
use asl_media::sync_fence::merge_fences_or_wait;
#[cfg(target_os = "android")]
use asl_media::sync_fence::poll_fence;
#[cfg(target_os = "android")]
use asl_ndk_compat::ahb::OwnedAhb;
#[cfg(target_os = "android")]
use std::os::fd::{AsFd, BorrowedFd};

use asl_foundation::sync::MutexUnpoisonExt;

/// Disjoint handle base matching Sentry's video dma-buf handle space.
pub const VIDEO_FRAME_ID_BASE: u32 = 0xC000_0000;

const FENCE_FALLBACK_TIMEOUT_MS: i32 = 2_000;

/// Metadata describing an acquired decoded video frame in [`LocalFrameStore`].
#[derive(Clone, Copy, Debug)]
pub struct StoredFrameMeta {
    pub pool_id: u64,
    pub buf_id: u64,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    /// Active crop rectangle `[left, top, right, bottom]`.
    pub crop: [i32; 4],
    pub dataspace: i32,
    pub fourcc: u32,
    pub cpu_readable: bool,
}

/// Refcounted hardware-decoded video frame holding an [`OwnedAImage`] (on Android) and merging
/// release fences from every consumer before returning the buffer slot to `AImageReader`.
pub struct StoredFrame {
    #[cfg(target_os = "android")]
    image: Mutex<Option<OwnedAImage>>,
    #[cfg(target_os = "android")]
    ahb: OwnedAhb,
    pub meta: StoredFrameMeta,
    release_fence: Mutex<Option<OwnedFd>>,
    in_flight: Arc<AtomicUsize>,
    on_freed: Arc<dyn Fn() + Send + Sync>,
}

// SAFETY: `OwnedAImage` is synchronized behind `Mutex`, `OwnedAhb` is thread-safe, and fences are
// merged under `Mutex`.
unsafe impl Send for StoredFrame {}
// SAFETY: Shared references synchronize all mutable access to `OwnedAImage` and `release_fence`.
unsafe impl Sync for StoredFrame {}

impl StoredFrame {
    #[cfg(target_os = "android")]
    pub fn from_aimage(
        image: OwnedAImage,
        ahb: OwnedAhb,
        meta: StoredFrameMeta,
        in_flight: Arc<AtomicUsize>,
        on_freed: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        in_flight.fetch_add(1, Ordering::AcqRel);
        Self {
            image: Mutex::new(Some(image)),
            ahb,
            meta,
            release_fence: Mutex::new(None),
            in_flight,
            on_freed,
        }
    }

    #[cfg(not(target_os = "android"))]
    pub fn new_host_test(
        meta: StoredFrameMeta,
        in_flight: Arc<AtomicUsize>,
        on_freed: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        in_flight.fetch_add(1, Ordering::AcqRel);
        Self {
            meta,
            release_fence: Mutex::new(None),
            in_flight,
            on_freed,
        }
    }

    #[cfg(target_os = "android")]
    pub fn hardware_buffer(&self) -> OwnedAhb {
        self.ahb.clone()
    }

    #[cfg(target_os = "android")]
    pub fn dup_acquire_fence(&self) -> Option<OwnedFd> {
        self.image
            .lock_unpoison()
            .as_ref()
            .and_then(OwnedAImage::dup_acquire_fence)
    }

    /// Merges a consumer hardware release fence into this frame's pending release fence.
    pub fn record_release_fence(&self, fence: OwnedFd) {
        let mut guard = self.release_fence.lock_unpoison();
        let merged = match guard.take() {
            Some(prev) => merge_fences_or_wait(prev, fence, FENCE_FALLBACK_TIMEOUT_MS),
            None => fence,
        };
        *guard = Some(merged);
    }

    #[cfg(test)]
    pub fn has_release_fence(&self) -> bool {
        self.release_fence.lock_unpoison().is_some()
    }

    #[cfg(target_os = "android")]
    fn with_nv12_planes<R>(
        &self,
        f: impl FnOnce(
            asl_libyuv::YuvPlane,
            asl_libyuv::YuvPlane,
            asl_libyuv::YuvPlane,
            CropRect,
        ) -> Result<R, String>,
    ) -> Result<R, String> {
        if !self.meta.cpu_readable {
            return Err(
                "video frame was decoded in zero-copy PRIVATE mode (not CPU-readable)".to_owned(),
            );
        }
        if let Some(fence) = self.dup_acquire_fence() {
            let _ = poll_fence(fence.as_fd(), FENCE_FALLBACK_TIMEOUT_MS);
        }
        let guard = self.image.lock_unpoison();
        let Some(img) = guard.as_ref() else {
            return Err("video frame already released".to_owned());
        };
        let planes = img.number_of_planes()?;
        if planes < 3 {
            return Err(format!("expected >= 3 YUV planes, got {planes}"));
        }
        let y_plane = img.plane_info(0)?;
        let u_plane = img.plane_info(1)?;
        let v_plane = img.plane_info(2)?;
        let [left, top, right, bottom] = self.meta.crop;
        let crop = CropRect {
            x: left.max(0) as usize,
            y: top.max(0) as usize,
            width: (right - left).max(1) as usize,
            height: (bottom - top).max(1) as usize,
        };
        f(y_plane, u_plane, v_plane, crop)
    }

    /// Waits for `acquire_fence` and writes NV12 matching the coded frame surface directly into a
    /// sealed capture `memfd`.
    #[cfg(target_os = "android")]
    pub fn copy_nv12_to_fd(
        &self,
        dst_fd: BorrowedFd<'_>,
    ) -> Result<crate::nv12_fd::WrittenNv12Layout, String> {
        self.with_nv12_planes(|y_plane, u_plane, v_plane, crop| {
            // SAFETY: `with_nv12_planes` keeps `AImage` locked and alive for the entire closure;
            // source planes do not alias `dst_fd`.
            unsafe {
                crate::nv12_fd::write_nv12_coded_to_sealed_fd(
                    y_plane,
                    u_plane,
                    v_plane,
                    self.meta.width as usize,
                    self.meta.height as usize,
                    crop,
                    dst_fd,
                )
            }
        })
    }

    /// Waits for `acquire_fence` and writes coded NV12 into `dst_fd` via a per-decoder
    /// [`crate::nv12_fd::CaptureMmapCache`], avoiding per-frame `mmap`/`munmap` churn.
    #[cfg(target_os = "android")]
    pub fn copy_nv12_to_cached_fd(
        &self,
        cache: &crate::nv12_fd::CaptureMmapCache,
        cap_index: u32,
        dst_fd: BorrowedFd<'_>,
    ) -> Result<crate::nv12_fd::WrittenNv12Layout, String> {
        self.with_nv12_planes(|y_plane, u_plane, v_plane, crop| {
            // SAFETY: `with_nv12_planes` keeps `AImage` locked and alive for the entire closure;
            // caller holds exclusive V4L2 capture ownership for `cap_index`.
            unsafe {
                cache.write_nv12_coded(
                    cap_index,
                    y_plane,
                    u_plane,
                    v_plane,
                    self.meta.width as usize,
                    self.meta.height as usize,
                    crop,
                    dst_fd,
                )
            }
        })
    }
}

impl Drop for StoredFrame {
    fn drop(&mut self) {
        // Release `AImage` BEFORE decrementing `in_flight` and notifying `on_freed` so the
        // `AImageReader` slot is guaranteed returned before the decoder renders the next frame.
        #[cfg(target_os = "android")]
        if let Some(img) = self.image.lock_unpoison().take() {
            let rel = self.release_fence.lock_unpoison().take();
            img.delete_async(rel);
        }
        self.in_flight.fetch_sub(1, Ordering::AcqRel);
        (self.on_freed)();
    }
}

struct StoreInner {
    next_id: u32,
    entries: HashMap<u32, Arc<StoredFrame>>,
}

/// Process-local handle table (`0xC000_0000..=0xFFFF_FFFF`) shared by decoder, encoder, and AHB
/// lease exporter within `CodecTrade`.
pub struct LocalFrameStore {
    inner: Mutex<StoreInner>,
}

impl Default for LocalFrameStore {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalFrameStore {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(StoreInner {
                next_id: VIDEO_FRAME_ID_BASE,
                entries: HashMap::new(),
            }),
        }
    }

    pub fn insert(&self, frame: Arc<StoredFrame>) -> u32 {
        let mut guard = self.inner.lock_unpoison();
        let id = alloc_frame_handle(&mut guard);
        guard.entries.insert(id, frame);
        id
    }

    pub fn get(&self, handle: u32) -> Option<Arc<StoredFrame>> {
        self.inner.lock_unpoison().entries.get(&handle).cloned()
    }

    pub fn release(&self, handle: u32, release_fence: Option<OwnedFd>) {
        let dropped = self.inner.lock_unpoison().entries.remove(&handle);
        if let Some(frame) = dropped {
            if let Some(fence) = release_fence {
                frame.record_release_fence(fence);
            }
            drop(frame);
        }
    }

    pub fn len(&self) -> usize {
        self.inner.lock_unpoison().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn alloc_frame_handle(inner: &mut StoreInner) -> u32 {
    loop {
        let id = inner.next_id;
        inner.next_id = inner.next_id.checked_add(1).unwrap_or(VIDEO_FRAME_ID_BASE);
        if inner.next_id < VIDEO_FRAME_ID_BASE {
            inner.next_id = VIDEO_FRAME_ID_BASE;
        }
        if !inner.entries.contains_key(&id) {
            return id;
        }
    }
}

type LeaseKey = (u64, u64, u64);

/// Coordinates cross-process AHB leases over [`AhbPoolSender`] with `Arc<StoredFrame>` keepalives
/// so decoded frames stay alive until remote peers release them with their release fences.
pub struct AhbLeaseBroker<T: AhbTransport> {
    sender: AhbPoolSender<T>,
    keepalives: Arc<Mutex<HashMap<LeaseKey, Arc<StoredFrame>>>>,
    next_lease_gen: AtomicU64,
}

impl<T: AhbTransport> AhbLeaseBroker<T> {
    pub fn new(transport: Arc<T>) -> Self {
        let keepalives: Arc<Mutex<HashMap<LeaseKey, Arc<StoredFrame>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let keepalives_cb = Arc::clone(&keepalives);
        let sender = AhbPoolSender::new(transport, move |pool_id, buf_id, generation, fence| {
            let frame = keepalives_cb
                .lock_unpoison()
                .remove(&(pool_id, buf_id, generation));
            if let Some(frame) = frame {
                if let Some(fd) = fence {
                    frame.record_release_fence(fd);
                }
                drop(frame);
            }
        });
        Self {
            sender,
            keepalives,
            next_lease_gen: AtomicU64::new(1),
        }
    }

    pub fn add_peer(&self, ctrl_fd: OwnedFd, side_fd: OwnedFd) -> io::Result<u64> {
        self.sender.add_peer(ctrl_fd, side_fd)
    }

    pub fn unregister_buffer(&self, pool_id: u64, buf_id: u64) {
        self.sender.unregister_buffer(pool_id, buf_id);
    }

    /// Leases `frame` to `peer_id` using `handle` and optional `acquire_fence`, returning
    /// `(pool_id, buf_id, lease_generation)` or a negative Linux errno.
    pub fn lease_with_handle(
        &self,
        peer_id: u64,
        frame: &Arc<StoredFrame>,
        handle: T::Handle,
        acquire_fence: Option<OwnedFd>,
    ) -> Result<(u64, u64, u64), i32> {
        let pool_id = frame.meta.pool_id;
        let buf_id = frame.meta.buf_id;
        let lease_gen = self.next_lease_gen.fetch_add(1, Ordering::Relaxed);
        let key = (pool_id, buf_id, lease_gen);

        self.keepalives
            .lock_unpoison()
            .insert(key, Arc::clone(frame));

        let req = AhbLeaseRequest {
            pool_id,
            buf_id,
            generation: lease_gen,
            handle,
            meta: AhbFrameMeta {
                crop: frame.meta.crop,
                dataspace: frame.meta.dataspace,
            },
            acquire_fence,
        };
        if let Err(err) = self.sender.lease_to_peer(peer_id, req) {
            self.keepalives.lock_unpoison().remove(&key);
            return Err(io_err_to_errno(&err));
        }
        Ok((pool_id, buf_id, lease_gen))
    }

    #[cfg(test)]
    pub fn active_keepalives(&self) -> usize {
        self.keepalives.lock_unpoison().len()
    }
}

#[cfg(target_os = "android")]
impl AhbLeaseBroker<asl_media::ahb_pool::AndroidAhbTransport> {
    pub fn lease_frame(
        &self,
        peer_id: u64,
        frame: &Arc<StoredFrame>,
    ) -> Result<(u64, u64, u64), i32> {
        let ahb = frame.hardware_buffer();
        let fence = frame.dup_acquire_fence();
        self.lease_with_handle(peer_id, frame, ahb, fence)
    }
}

fn io_err_to_errno(err: &io::Error) -> i32 {
    match err.kind() {
        io::ErrorKind::NotConnected
        | io::ErrorKind::BrokenPipe
        | io::ErrorKind::ConnectionReset => -libc::EPIPE,
        io::ErrorKind::InvalidInput => -libc::EINVAL,
        io::ErrorKind::TimedOut => -libc::ETIMEDOUT,
        _ => err.raw_os_error().map_or(-libc::EIO, |e| -e),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd, RawFd};
    use std::sync::mpsc;
    use std::time::Duration;

    use asl_media::ahb_pool::{AhbBufferMeta, AhbPoolReceiver, AhbTransport};
    use asl_media::seqpacket::{create_seqpacket_pair, create_stream_pair};
    use rustix::pipe::pipe;

    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct MockHandle(u64);

    struct MockTransport;

    impl AhbTransport for MockTransport {
        type Handle = MockHandle;

        fn describe(&self, _handle: &Self::Handle) -> AhbBufferMeta {
            AhbBufferMeta {
                width: 1280,
                height: 720,
                format: 0x23,
                usage: 0x100,
            }
        }

        fn send_handle(&self, side_fd: RawFd, handle: &Self::Handle) -> io::Result<()> {
            // SAFETY: Borrowing open `side_fd` temporarily via `ManuallyDrop` for mock transport.
            let mut file =
                std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(side_fd) });
            file.write_all(&handle.0.to_le_bytes())
        }

        fn recv_handle(&self, side_fd: RawFd) -> io::Result<Self::Handle> {
            // SAFETY: Borrowing open `side_fd` temporarily via `ManuallyDrop` for mock transport.
            let mut file =
                std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(side_fd) });
            let mut buf = [0u8; 8];
            file.read_exact(&mut buf)?;
            Ok(MockHandle(u64::from_le_bytes(buf)))
        }
    }

    fn test_meta(pool_id: u64, buf_id: u64, generation: u64) -> StoredFrameMeta {
        StoredFrameMeta {
            pool_id,
            buf_id,
            generation,
            width: 1280,
            height: 720,
            crop: [0, 0, 1280, 720],
            dataspace: 0,
            fourcc: crate::protocol::FOURCC_NV12,
            cpu_readable: false,
        }
    }

    #[test]
    fn local_frame_store_allocates_high_handles_and_invokes_on_freed() {
        let store = LocalFrameStore::new();
        let in_flight = Arc::new(AtomicUsize::new(0));
        let freed = Arc::new(AtomicUsize::new(0));
        let freed_cb = Arc::clone(&freed);

        let frame = Arc::new(StoredFrame::new_host_test(
            test_meta(1, 1, 1),
            Arc::clone(&in_flight),
            Arc::new(move || {
                freed_cb.fetch_add(1, Ordering::Relaxed);
            }),
        ));
        let h = store.insert(frame);
        assert!(h >= VIDEO_FRAME_ID_BASE);
        assert_eq!(in_flight.load(Ordering::Acquire), 1);

        let extra = store.get(h).expect("frame present");
        let (r, _w) = pipe().expect("pipe");
        store.release(h, Some(r));
        assert!(store.is_empty());
        assert!(extra.has_release_fence());
        assert_eq!(freed.load(Ordering::Relaxed), 0);

        drop(extra);
        assert_eq!(in_flight.load(Ordering::Acquire), 0);
        assert_eq!(freed.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn ahb_lease_broker_keeps_frame_alive_until_receiver_releases_with_fence() {
        let transport = Arc::new(MockTransport);
        let broker = AhbLeaseBroker::new(Arc::clone(&transport));

        let (frame_tx, frame_rx) = mpsc::channel();
        let receiver = AhbPoolReceiver::new(
            transport,
            move |frame| {
                let _ = frame_tx.send(frame);
            },
            |_ch, _pool, _buf| {},
        );

        let (ctrl_s, ctrl_r) = create_seqpacket_pair().expect("ctrl pair");
        let (side_s, side_r) = create_stream_pair().expect("side pair");
        let peer_id = broker.add_peer(ctrl_s, side_s).expect("sender add_peer");
        let chan_id = receiver
            .add_peer(ctrl_r, side_r)
            .expect("receiver add_peer");

        let in_flight = Arc::new(AtomicUsize::new(0));
        let (freed_tx, freed_rx) = mpsc::channel();
        let frame = Arc::new(StoredFrame::new_host_test(
            test_meta(7, 3, 1),
            Arc::clone(&in_flight),
            Arc::new(move || {
                let _ = freed_tx.send(());
            }),
        ));

        let (pool_id, buf_id, lease_gen) = broker
            .lease_with_handle(peer_id, &frame, MockHandle(0xABCD), None)
            .expect("lease_with_handle");
        assert_eq!((pool_id, buf_id), (7, 3));
        assert_eq!(broker.active_keepalives(), 1);

        // Drop our local reference; broker keepalive keeps frame alive.
        let raw_check = Arc::downgrade(&frame);
        drop(frame);
        assert!(raw_check.upgrade().is_some());

        let got = frame_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("receiver got frame");
        assert_eq!(got.peer_channel_id, chan_id);
        assert_eq!(got.handle, MockHandle(0xABCD));
        assert_eq!((got.pool_id, got.buf_id, got.generation), (7, 3, lease_gen));

        let (rel_r, _rel_w) = pipe().expect("release fence pipe");
        let _raw_fd = rel_r.as_raw_fd();
        receiver
            .release_lease(chan_id, pool_id, buf_id, lease_gen, Some(rel_r))
            .expect("release_lease");

        freed_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("frame freed after remote release");
        assert_eq!(in_flight.load(Ordering::Acquire), 0);
        assert_eq!(broker.active_keepalives(), 0);
    }
}
