//! Zero-copy 3D `ColorBuffer` `AHardwareBuffer` exporter built on `AhbPoolSender`
//! for `GraphicsService -> CodecService` screen recording.

use std::collections::HashMap;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use asl_media::ahb_pool::{AhbFrameMeta, AhbLeaseRequest, AhbPoolSender, AhbTransport};
use asl_media::sync_fence::poll_fence;

use crate::bridge::{ADATASPACE_SRGB, ExportedColorBufferAhb};
use crate::imported_ahb::{NATIVE_2D_ID_BASE, ahb_format_to_drm_fourcc, is_external_ahb_handle};
use crate::util::MutexUnpoisonExt;

const RELEASE_FENCE_WAIT_MS: i32 = 2_000;

type LeaseKey = (u64, u64, u64); // (pool_id, buf_id, generation)
type OpenAcquireCbFn<H> = Arc<dyn Fn(u32) -> Option<H> + Send + Sync>;
type CloseCbFn = Arc<dyn Fn(u32) + Send + Sync>;

struct InFlightExport<H> {
    cb_handle: u32,
    _handle: H,
}

struct OpenCbGuard<'a> {
    cb_handle: u32,
    on_close: &'a CloseCbFn,
    armed: bool,
}

impl Drop for OpenCbGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            (self.on_close)(self.cb_handle);
        }
    }
}

/// Manages zero-copy `AhbPoolSender` export of 3D `ColorBuffer` handles to cross-process consumers
/// (such as `CodecService`'s hardware encoder) with refcounted lifetime and VRAM eviction on destroy.
pub struct ColorBufferAhbExporter<T: AhbTransport> {
    // Drop `sender` before `in_flight` / `on_close_cb` so peer teardown auto-releases in-flight
    // leases cleanly while `in_flight` and `on_close_cb` remain live.
    sender: AhbPoolSender<T>,
    pool_id: u64,
    next_generation: AtomicU64,
    in_flight: Arc<Mutex<HashMap<LeaseKey, InFlightExport<T::Handle>>>>,
    transport: Arc<T>,
    open_and_acquire: OpenAcquireCbFn<T::Handle>,
    on_close_cb: CloseCbFn,
}

impl<T: AhbTransport> ColorBufferAhbExporter<T> {
    /// Creates a generic exporter. `open_and_acquire(cb_handle)` must increment the ColorBuffer's
    /// reference count and acquire its backing handle (or return `None` with no refcount delta);
    /// `on_close_cb(cb_handle)` decrements that reference when the lease completes or fails.
    pub fn with_transport(
        transport: Arc<T>,
        open_and_acquire: impl Fn(u32) -> Option<T::Handle> + Send + Sync + 'static,
        on_close_cb: impl Fn(u32) + Send + Sync + 'static,
    ) -> Self {
        let pool_id = AhbPoolSender::<T>::alloc_pool_id();
        let in_flight: Arc<Mutex<HashMap<LeaseKey, InFlightExport<T::Handle>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let on_close_cb: CloseCbFn = Arc::new(on_close_cb);

        let in_flight_cb = Arc::clone(&in_flight);
        let close_cb = Arc::clone(&on_close_cb);
        let sender = AhbPoolSender::new(
            Arc::clone(&transport),
            move |p_id, buf_id, generation, release_fence| {
                let entry = in_flight_cb
                    .lock_unpoison()
                    .remove(&(p_id, buf_id, generation));
                if let Some(entry) = entry {
                    if let Some(fence) = release_fence {
                        // Wait for the consumer GPU/encoder to finish reading the exported buffer
                        // before releasing the ColorBuffer reference and backing AHB.
                        let _ = poll_fence(fence.as_fd(), RELEASE_FENCE_WAIT_MS);
                    }
                    close_cb(entry.cb_handle);
                    drop(entry);
                }
            },
        );

        Self {
            sender,
            pool_id,
            next_generation: AtomicU64::new(1),
            in_flight,
            transport,
            open_and_acquire: Arc::new(open_and_acquire),
            on_close_cb,
        }
    }

    pub fn pool_id(&self) -> u64 {
        self.pool_id
    }

    /// Attaches an AHB consumer peer (`ctrl_fd`, `side_fd`) and returns its `peer_id`.
    pub fn attach_consumer(&self, ctrl_fd: OwnedFd, side_fd: OwnedFd) -> Result<u64, i32> {
        self.sender
            .add_peer(ctrl_fd, side_fd)
            .map_err(|err| err.raw_os_error().unwrap_or(libc::EIO))
    }

    /// Exports 3D `ColorBuffer` `cb_handle` to `peer_id` over `AhbPoolSender`, holding an open
    /// `ColorBuffer` reference and backing handle alive until the consumer releases the lease.
    pub fn export_color_buffer(
        &self,
        cb_handle: u32,
        peer_id: u64,
        acquire_fence: Option<OwnedFd>,
    ) -> Result<ExportedColorBufferAhb, i32> {
        if cb_handle == 0 || cb_handle >= NATIVE_2D_ID_BASE || is_external_ahb_handle(cb_handle) {
            return Err(libc::EINVAL);
        }
        if !self.sender.has_peer(peer_id) {
            return Err(libc::ENOENT);
        }

        let handle = (self.open_and_acquire)(cb_handle).ok_or(libc::ENOENT)?;
        let mut guard = OpenCbGuard {
            cb_handle,
            on_close: &self.on_close_cb,
            armed: true,
        };

        let meta = self.transport.describe(&handle);
        let width = meta.width.max(1);
        let height = meta.height.max(1);
        let fourcc = ahb_format_to_drm_fourcc(meta.format).map_err(|fmt| {
            log::warn!("export_color_buffer({cb_handle}): unsupported AHB format 0x{fmt:x}");
            libc::EINVAL
        })?;
        let buf_id = u64::from(cb_handle);
        let generation = self.next_generation.fetch_add(1, Ordering::Relaxed);
        let key = (self.pool_id, buf_id, generation);

        {
            let mut map = self.in_flight.lock_unpoison();
            map.insert(
                key,
                InFlightExport {
                    cb_handle,
                    _handle: handle.clone(),
                },
            );
        }
        guard.armed = false;

        let req = AhbLeaseRequest {
            pool_id: self.pool_id,
            buf_id,
            generation,
            handle,
            meta: AhbFrameMeta {
                crop: [0, 0, width as i32, height as i32],
                dataspace: ADATASPACE_SRGB,
            },
            acquire_fence,
        };
        if let Err(err) = self.sender.lease_to_peer(peer_id, req) {
            let entry = self.in_flight.lock_unpoison().remove(&key);
            if let Some(entry) = entry {
                (self.on_close_cb)(entry.cb_handle);
            }
            return Err(map_sender_err(&err));
        }

        Ok(ExportedColorBufferAhb {
            pool_id: self.pool_id,
            buf_id,
            generation,
            width,
            height,
            fourcc,
        })
    }

    /// Broadcasts `Unregister` for `cb_handle` to any consumer peer that previously cached it so
    /// stale `EGLImage` / `OwnedAhb` entries are evicted immediately when a 3D buffer is destroyed.
    pub fn unregister_color_buffer(&self, cb_handle: u32) {
        if cb_handle == 0 || cb_handle >= NATIVE_2D_ID_BASE || is_external_ahb_handle(cb_handle) {
            return;
        }
        self.sender
            .unregister_buffer(self.pool_id, u64::from(cb_handle));
    }
}

fn map_sender_err(err: &io::Error) -> i32 {
    match err.kind() {
        io::ErrorKind::NotConnected => libc::ENOENT,
        io::ErrorKind::BrokenPipe => libc::EPIPE,
        _ => err.raw_os_error().unwrap_or(libc::EIO),
    }
}

#[cfg(all(target_os = "android", feature = "android-graphics"))]
mod android_impl {
    use std::sync::Arc;

    use asl_media::ahb_pool::AndroidAhbTransport;
    use asl_ndk_compat::ahb::OwnedAhb;

    use crate::bridge;

    use super::ColorBufferAhbExporter;

    pub type AndroidColorBufferAhbExporter = ColorBufferAhbExporter<AndroidAhbTransport>;

    impl AndroidColorBufferAhbExporter {
        pub fn new_android() -> Self {
            Self::with_transport(
                Arc::new(AndroidAhbTransport),
                open_and_acquire_android_cb,
                bridge::close_color_buffer,
            )
        }
    }

    fn open_and_acquire_android_cb(cb_handle: u32) -> Option<OwnedAhb> {
        if !bridge::open_color_buffer(cb_handle) {
            return None;
        }
        let Some(ptr) = bridge::acquire_ahb(cb_handle) else {
            bridge::close_color_buffer(cb_handle);
            return None;
        };
        // SAFETY: `bridge::acquire_ahb` returns one freshly acquired `+1` `AHardwareBuffer*`.
        Some(unsafe { OwnedAhb::from_raw(ptr.cast()) })
    }
}

#[cfg(all(target_os = "android", feature = "android-graphics"))]
pub use android_impl::AndroidColorBufferAhbExporter;

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    use asl_media::ahb_pool::{AhbPoolReceiver, MockAhbHandle, MockAhbTransport};
    use asl_media::seqpacket::{create_seqpacket_pair, create_stream_pair};

    use crate::pixel::DRM_FORMAT_ABGR8888;

    use super::ColorBufferAhbExporter;

    #[test]
    fn export_and_unregister_color_buffer_roundtrip() {
        let open_refs = Arc::new(AtomicUsize::new(0));
        let open_inc = Arc::clone(&open_refs);
        let open_dec = Arc::clone(&open_refs);

        let exporter = ColorBufferAhbExporter::with_transport(
            Arc::new(MockAhbTransport::default()),
            move |cb| {
                open_inc.fetch_add(1, Ordering::SeqCst);
                Some(MockAhbHandle::with_format(u64::from(cb), 1080, 2400, 1))
            },
            move |_| {
                open_dec.fetch_sub(1, Ordering::SeqCst);
            },
        );

        let (frame_tx, frame_rx) = mpsc::channel();
        let (evict_tx, evict_rx) = mpsc::channel();
        let receiver = AhbPoolReceiver::new(
            Arc::new(MockAhbTransport::default()),
            move |f| {
                let _ = frame_tx.send(f);
            },
            move |pid, pool, buf| {
                let _ = evict_tx.send((pid, pool, buf));
            },
        );

        let (ctrl_s, ctrl_r) = create_seqpacket_pair().expect("ctrl pair");
        let (side_s, side_r) = create_stream_pair().expect("side pair");
        let peer_id = exporter
            .attach_consumer(ctrl_s, side_s)
            .expect("attach_consumer");
        let chan_id = receiver.add_peer(ctrl_r, side_r).expect("add_peer");

        // Rejects non-3D handles.
        assert_eq!(
            exporter.export_color_buffer(0x8000_0001, peer_id, None),
            Err(libc::EINVAL)
        );
        assert_eq!(
            exporter.export_color_buffer(0xC000_0000, peer_id, None),
            Err(libc::EINVAL)
        );

        let exported = exporter
            .export_color_buffer(0x4000_0005, peer_id, None)
            .expect("export 3D cb");
        assert_eq!(exported.pool_id, exporter.pool_id());
        assert_eq!(exported.buf_id, 0x4000_0005);
        assert_eq!(
            (exported.width, exported.height, exported.fourcc),
            (1080, 2400, DRM_FORMAT_ABGR8888)
        );
        assert_eq!(open_refs.load(Ordering::SeqCst), 1);

        let rx_frame = frame_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("received exported frame");
        assert_eq!(rx_frame.handle.tag, 0x4000_0005);
        assert_eq!(
            (rx_frame.pool_id, rx_frame.buf_id, rx_frame.generation),
            (exported.pool_id, exported.buf_id, exported.generation)
        );

        // Consumer releases the lease -> exporter closes its ColorBuffer reference.
        receiver
            .release_lease(
                chan_id,
                rx_frame.pool_id,
                rx_frame.buf_id,
                rx_frame.generation,
                None,
            )
            .expect("release_lease");
        for _ in 0..50 {
            if open_refs.load(Ordering::SeqCst) == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(open_refs.load(Ordering::SeqCst), 0);

        // Destroying the 3D ColorBuffer triggers Unregister -> consumer evicts cached handle.
        exporter.unregister_color_buffer(0x4000_0005);
        assert_eq!(
            evict_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("evicted"),
            (chan_id, exporter.pool_id(), 0x4000_0005)
        );
    }

    #[test]
    fn export_waits_for_release_fence_before_closing_color_buffer() {
        let open_refs = Arc::new(AtomicUsize::new(0));
        let open_inc = Arc::clone(&open_refs);
        let open_dec = Arc::clone(&open_refs);

        let exporter = ColorBufferAhbExporter::with_transport(
            Arc::new(MockAhbTransport::default()),
            move |cb| {
                open_inc.fetch_add(1, Ordering::SeqCst);
                Some(MockAhbHandle::with_format(u64::from(cb), 1280, 720, 1))
            },
            move |_| {
                open_dec.fetch_sub(1, Ordering::SeqCst);
            },
        );

        let (frame_tx, frame_rx) = mpsc::channel();
        let receiver = AhbPoolReceiver::new(
            Arc::new(MockAhbTransport::default()),
            move |f| {
                let _ = frame_tx.send(f);
            },
            |_, _, _| {},
        );

        let (ctrl_s, ctrl_r) = create_seqpacket_pair().expect("ctrl pair");
        let (side_s, side_r) = create_stream_pair().expect("side pair");
        let peer_id = exporter
            .attach_consumer(ctrl_s, side_s)
            .expect("attach_consumer");
        let chan_id = receiver.add_peer(ctrl_r, side_r).expect("add_peer");

        let _exported = exporter
            .export_color_buffer(0x4000_0010, peer_id, None)
            .expect("export");
        let rx_frame = frame_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("frame");
        assert_eq!(open_refs.load(Ordering::SeqCst), 1);

        // Release with an unsignaled fence pipe: exporter must keep the ColorBuffer open until
        // the fence signals.
        let (fence_r, fence_w) = rustix::pipe::pipe().expect("pipe");
        receiver
            .release_lease(
                chan_id,
                rx_frame.pool_id,
                rx_frame.buf_id,
                rx_frame.generation,
                Some(fence_r),
            )
            .expect("release_lease");
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(
            open_refs.load(Ordering::SeqCst),
            1,
            "ColorBuffer closed before consumer release fence signaled"
        );

        assert_eq!(rustix::io::write(&fence_w, &[1u8]).expect("signal"), 1);
        for _ in 0..50 {
            if open_refs.load(Ordering::SeqCst) == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(open_refs.load(Ordering::SeqCst), 0);
    }
}
