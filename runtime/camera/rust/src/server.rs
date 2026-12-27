//! Multi-client fanout host camera P2P D-Bus server (`dev.asl.Camera1` at
//! `<dataDir>/run/camera/camera`).
//!
//! Serves `ListCameras` purely from cached startup metadata without opening Android camera
//! hardware, fans out active `(camera_index, mode)` streams across concurrent clients,
//! drives zero-allocation `libyuv` CPU conversions directly into pre-mapped sealed `memfd` slots,
//! and manages cross-process AHB leases via [`asl_media::ahb_pool::AhbPoolSender`].

use std::collections::{HashMap, VecDeque};
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use asl_dbus::{AuthMode, Errno, P2pDbusServer, errno_to_dbus, errno_with_msg, io_err_to_dbus};
use asl_dbus_contracts::camera::{
    CAM_FACING_FRONT, CAM_PIXFMT_NV12, CAM_STREAM_MODE_CPU_MEMFD, CAM_STREAM_MODE_HW_AHB,
    CAMERA_OBJECT_PATH,
};
use asl_foundation::sync::lock_unpoison;
use asl_libyuv::{CameraConvertScratch, RotationMode, YuvPlane};
use asl_media::ahb_pool::{AhbPoolSender, AhbTransport};
use log::{info, warn};
use tokio::sync::{Mutex as AsyncMutex, mpsc};

use crate::client::{CameraSignal, ClientStream, ClientStreamInner};
use crate::dbus_service::CameraClientHandler;
use crate::hw_pool::{HwFrameRef, HwLeaseTracker, LeasedFrameInfo};
use crate::protocol::{
    CameraError, CameraHost, MAX_CLIENT_SLOTS, NativeCameraDeviceInfo, NativeCpuFrameMeta,
    StreamKey, pixfmt_to_libyuv,
};

const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

/// Callback receiving a published HW frame from an [`HwStreamHandle`].
pub type HwFrameSink<T> = Arc<dyn Fn(HwFrameRef<T>, i64) + Send + Sync>;

/// Running hardware capture backend handle (Android `AndroidHwStream` or host test mock).
pub trait HwStreamHandle: Send + Sync {
    fn window_ptr(&self) -> u64;
    fn update_transform(&self, rotation_deg: u32, mirror_h: bool);
}

/// Parameters for instantiating one hardware capture stream via [`HwStreamFactory`].
#[derive(Clone, Copy, Debug)]
pub struct HwStartParams {
    pub camera_index: u32,
    pub width: u32,
    pub height: u32,
    pub initial_rotation_deg: u32,
    pub initial_mirror_h: bool,
}

/// Factory creating platform-specific `HW_AHB` capture streams.
pub trait HwStreamFactory<T: AhbTransport>: Send + Sync + 'static {
    fn start_hw_stream(
        &self,
        params: HwStartParams,
        ahb_sender: Arc<AhbPoolSender<T>>,
        on_frame: HwFrameSink<T>,
    ) -> Result<Box<dyn HwStreamHandle>, String>;
}

/// Parameters parsed from `StartStream` for registering a client subscriber.
#[derive(Clone, Copy, Debug)]
pub struct ClientStartParams {
    pub camera_index: u32,
    pub mode: u32,
    pub pixfmt: u32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub num_slots: u32,
}

struct ActiveStreamEntry<T: AhbTransport> {
    width: u32,
    height: u32,
    confirmed_gen: u64,
    hw_handle: Option<Box<dyn HwStreamHandle>>,
    subscribers: HashMap<u64, Arc<ClientStream<T>>>,
}

pub(crate) struct ServerShared<T: AhbTransport> {
    pub(crate) devices: Vec<NativeCameraDeviceInfo>,
    host: Arc<dyn CameraHost>,
    ahb_sender: Arc<AhbPoolSender<T>>,
    lease_tracker: Arc<HwLeaseTracker<T>>,
    hw_factory: Arc<dyn HwStreamFactory<T>>,
    next_client_id: AtomicU64,
    next_stream_gen: AtomicU64,
    confirmed_stream_gen: AtomicU64,
    active_streams: AtomicU32,
    lifecycle_lock: AsyncMutex<()>,
    streams: Mutex<HashMap<StreamKey, ActiveStreamEntry<T>>>,
}

impl<T: AhbTransport> ServerShared<T> {
    pub(crate) fn alloc_client_id(&self) -> u64 {
        self.next_client_id.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn attach_ahb_consumer(
        &self,
        ctrl_fd: OwnedFd,
        side_fd: OwnedFd,
    ) -> asl_dbus::Result<u64> {
        self.ahb_sender
            .add_peer(ctrl_fd, side_fd)
            .map_err(|e| io_err_to_dbus(&e))
    }

    pub(crate) fn lease_client_slot(
        &self,
        client: &ClientStream<T>,
        slot_index: u32,
        peer_id: u64,
    ) -> asl_dbus::Result<LeasedFrameInfo> {
        let Some(frame) = client.held_hw_frame(slot_index) else {
            return Err(errno_to_dbus(Errno::ENOENT));
        };
        self.lease_tracker
            .lease_frame(&self.ahb_sender, peer_id, &frame)
    }

    pub(crate) async fn start_client_stream(
        self: &Arc<Self>,
        client_id: u64,
        params: ClientStartParams,
        signal_tx: mpsc::UnboundedSender<CameraSignal>,
    ) -> asl_dbus::Result<Arc<ClientStream<T>>> {
        let device = self.validate_start_params(params)?;
        let output_format =
            pixfmt_to_libyuv(params.pixfmt).ok_or_else(|| errno_to_dbus(Errno::EINVAL))?;
        let expected_bytes = output_format
            .layout(params.width as usize, params.height as usize)
            .map_err(|_| errno_to_dbus(Errno::EINVAL))?
            .bytes_written;
        let max_slots = params.num_slots.clamp(1, MAX_CLIENT_SLOTS);
        let key: StreamKey = (params.camera_index, params.mode);

        let client = Arc::new(ClientStream {
            client_id,
            key,
            output_format,
            expected_bytes,
            width: params.width,
            height: params.height,
            max_slots,
            signal_tx,
            inner: Mutex::new(ClientStreamInner {
                cpu_slots: HashMap::new(),
                scratch: CameraConvertScratch::new(),
                ready_queue: VecDeque::new(),
                held_hw_frames: HashMap::new(),
                sequence: 0,
            }),
        });

        let _guard = self.lifecycle_lock.lock().await;
        {
            let mut streams = lock_unpoison(&self.streams);
            if let Some(entry) = streams.get_mut(&key) {
                if params.mode == CAM_STREAM_MODE_HW_AHB
                    && (entry.width != params.width || entry.height != params.height)
                {
                    return Err(errno_with_msg(
                        Errno::EBUSY,
                        format!(
                            "camera {} HW stream active at {}x{} (requested {}x{})",
                            params.camera_index,
                            entry.width,
                            entry.height,
                            params.width,
                            params.height
                        ),
                    ));
                }
                entry.subscribers.insert(client_id, Arc::clone(&client));
                return Ok(client);
            }
        }

        let hw_handle = self.prepare_hw_handle(params, &device)?;
        let surface_window = hw_handle.as_ref().map_or(0, |h| h.window_ptr());
        // Register the HW handle before awaiting `host.start_stream` so initial display rotation
        // compensation delivered during CameraX bind lands on `hw_handle` immediately.
        lock_unpoison(&self.streams).insert(
            key,
            ActiveStreamEntry {
                width: params.width,
                height: params.height,
                confirmed_gen: 0,
                hw_handle,
                subscribers: HashMap::new(),
            },
        );
        if let Err(err) = self
            .host
            .start_stream(
                params.camera_index,
                params.mode,
                params.width,
                params.height,
                params.fps.max(1),
                surface_window,
            )
            .await
        {
            // Drop the removed `ActiveStreamEntry` strictly OUTSIDE `self.streams` lock:
            // `AndroidHwStream::drop` joins `asl-cam-gl-*`, which may call `dispatch_hw_frame`
            // and acquire `self.streams`.
            let removed = lock_unpoison(&self.streams).remove(&key);
            drop(removed);
            return Err(err.into_dbus_error());
        }

        let new_count = {
            let mut streams = lock_unpoison(&self.streams);
            if let Some(entry) = streams.get_mut(&key) {
                let stream_gen = self.next_stream_gen.fetch_add(1, Ordering::Relaxed);
                entry.confirmed_gen = stream_gen;
                self.confirmed_stream_gen
                    .store(stream_gen, Ordering::Release);
                entry.subscribers.insert(client_id, Arc::clone(&client));
            }
            streams.len() as u32
        };
        self.update_active_count(new_count);
        Ok(client)
    }

    pub(crate) async fn stop_client_stream(&self, client: &ClientStream<T>) {
        client.clear_state();
        let _guard = self.lifecycle_lock.lock().await;
        let removed_entry = {
            let mut streams = lock_unpoison(&self.streams);
            let Some(entry) = streams.get_mut(&client.key) else {
                return;
            };
            entry.subscribers.remove(&client.client_id);
            if entry.subscribers.is_empty() {
                streams.remove(&client.key)
            } else {
                None
            }
        };
        if let Some(entry) = removed_entry {
            // Stop CameraX first so its Surface stops producing before `MediaImageReader` drops.
            self.host.stop_stream(client.key.0, client.key.1).await;
            drop(entry);
            let remaining = lock_unpoison(&self.streams).len() as u32;
            self.update_active_count(remaining);
        }
    }

    fn dispatch_cpu_frame(&self, meta: NativeCpuFrameMeta, y: &[u8], u: &[u8], v: &[u8]) {
        let subscribers = self.snapshot_subscribers((meta.camera_index, CAM_STREAM_MODE_CPU_MEMFD));
        if subscribers.is_empty() {
            return;
        }
        let rotation =
            RotationMode::from_degrees(meta.rotation_deg).unwrap_or(RotationMode::Rotate0);
        let y_plane = YuvPlane {
            ptr: y.as_ptr(),
            len: y.len(),
            row_stride: meta.stride_y as usize,
            pixel_stride: 1,
        };
        let u_plane = YuvPlane {
            ptr: u.as_ptr(),
            len: u.len(),
            row_stride: meta.stride_u as usize,
            pixel_stride: meta.uv_pixel_stride as usize,
        };
        let v_plane = YuvPlane {
            ptr: v.as_ptr(),
            len: v.len(),
            row_stride: meta.stride_v as usize,
            pixel_stride: meta.uv_pixel_stride as usize,
        };

        for sub in subscribers {
            sub.deliver_cpu_frame(meta, rotation, y_plane, u_plane, v_plane);
        }
    }

    fn dispatch_hw_frame(&self, camera_index: u32, frame: &HwFrameRef<T>, timestamp_ns: i64) {
        let subscribers = self.snapshot_subscribers((camera_index, CAM_STREAM_MODE_HW_AHB));
        for sub in subscribers {
            sub.deliver_hw_frame(frame, timestamp_ns);
        }
    }

    fn update_hw_transform(&self, camera_index: u32, rotation_deg: u32, mirror_h: bool) {
        if let Some(entry) =
            lock_unpoison(&self.streams).get(&(camera_index, CAM_STREAM_MODE_HW_AHB))
            && let Some(ref handle) = entry.hw_handle
        {
            handle.update_transform(rotation_deg, mirror_h);
        }
    }

    fn report_stream_error(&self, camera_index: u32, mode: u32, error: CameraError) {
        let error_name = error.into_dbus_error().error_name().to_owned();
        let targets: Vec<Arc<ClientStream<T>>> = {
            let streams = lock_unpoison(&self.streams);
            if camera_index == u32::MAX {
                streams
                    .values()
                    .flat_map(|e| e.subscribers.values().cloned())
                    .collect()
            } else {
                streams
                    .get(&(camera_index, mode))
                    .map_or_default(|e| e.subscribers.values().cloned().collect())
            }
        };
        for sub in targets {
            sub.send_error(error_name.clone());
        }
    }

    async fn force_stop_streams_up_to(&self, max_gen: u64, error: Option<CameraError>) {
        let _guard = self.lifecycle_lock.lock().await;
        let (drained, remaining) = {
            let mut streams = lock_unpoison(&self.streams);
            let keys: Vec<StreamKey> = streams
                .iter()
                .filter(|(_, entry)| entry.confirmed_gen > 0 && entry.confirmed_gen <= max_gen)
                .map(|(&key, _)| key)
                .collect();
            let mut drained = Vec::with_capacity(keys.len());
            for key in keys {
                if let Some(entry) = streams.remove(&key) {
                    drained.push(entry);
                }
            }
            (drained, streams.len() as u32)
        };
        let error_name = error.map(|err| err.into_dbus_error().error_name().to_owned());
        for entry in drained {
            for sub in entry.subscribers.values() {
                sub.clear_state();
                if let Some(ref name) = error_name {
                    sub.send_error(name.clone());
                }
            }
            drop(entry);
        }
        self.update_active_count(remaining);
    }

    fn validate_start_params(
        &self,
        params: ClientStartParams,
    ) -> asl_dbus::Result<NativeCameraDeviceInfo> {
        let Some(dev) = self
            .devices
            .iter()
            .find(|d| d.camera_index == params.camera_index)
            .cloned()
        else {
            return Err(errno_to_dbus(Errno::ENODEV));
        };
        if params.width == 0 || params.height == 0 {
            return Err(errno_to_dbus(Errno::EINVAL));
        }
        match params.mode {
            CAM_STREAM_MODE_CPU_MEMFD => Ok(dev),
            CAM_STREAM_MODE_HW_AHB => {
                if !dev.supports_hw_zero_copy {
                    return Err(errno_to_dbus(Errno::EOPNOTSUPP));
                }
                if params.pixfmt != CAM_PIXFMT_NV12 {
                    return Err(errno_to_dbus(Errno::EINVAL));
                }
                Ok(dev)
            }
            _ => Err(errno_to_dbus(Errno::EINVAL)),
        }
    }

    fn prepare_hw_handle(
        self: &Arc<Self>,
        params: ClientStartParams,
        device: &NativeCameraDeviceInfo,
    ) -> asl_dbus::Result<Option<Box<dyn HwStreamHandle>>> {
        if params.mode != CAM_STREAM_MODE_HW_AHB {
            return Ok(None);
        }
        let shared_cb = Arc::clone(self);
        let cam_idx = params.camera_index;
        let on_frame: HwFrameSink<T> = Arc::new(move |frame, ts_ns| {
            shared_cb.dispatch_hw_frame(cam_idx, &frame, ts_ns);
        });
        let hw_params = HwStartParams {
            camera_index: cam_idx,
            width: params.width,
            height: params.height,
            initial_rotation_deg: device.sensor_orientation % 360,
            initial_mirror_h: device.facing == CAM_FACING_FRONT,
        };
        self.hw_factory
            .start_hw_stream(hw_params, Arc::clone(&self.ahb_sender), on_frame)
            .map(Some)
            .map_err(|err| {
                warn!("camera {cam_idx} HW stream init failed: {err}");
                errno_with_msg(Errno::EBUSY, err)
            })
    }

    fn snapshot_subscribers(&self, key: StreamKey) -> Vec<Arc<ClientStream<T>>> {
        lock_unpoison(&self.streams)
            .get(&key)
            .map_or_default(|entry| entry.subscribers.values().cloned().collect())
    }

    fn update_active_count(&self, new_count: u32) {
        let prev = self.active_streams.swap(new_count, Ordering::AcqRel);
        if (prev == 0) != (new_count == 0) {
            self.host.on_active_streams_changed(new_count);
        }
    }
}

/// Running host camera P2P D-Bus server.
pub struct CameraServer<T: AhbTransport> {
    dbus_server: P2pDbusServer,
    shared: Arc<ServerShared<T>>,
}

impl<T: AhbTransport> CameraServer<T> {
    /// Starts the async P2P D-Bus camera server on the active Tokio runtime.
    pub fn start(
        socket_path: PathBuf,
        devices: Vec<NativeCameraDeviceInfo>,
        host: Arc<dyn CameraHost>,
        transport: Arc<T>,
        hw_factory: Arc<dyn HwStreamFactory<T>>,
    ) -> Result<Self, String> {
        let lease_tracker = Arc::new(HwLeaseTracker::new());
        let tracker_cb = Arc::clone(&lease_tracker);
        let ahb_sender = Arc::new(AhbPoolSender::new(
            transport,
            move |pool_id, buf_id, generation, fence| {
                tracker_cb.on_released(pool_id, buf_id, generation, fence);
            },
        ));
        let shared = Arc::new(ServerShared {
            devices,
            host,
            ahb_sender,
            lease_tracker,
            hw_factory,
            next_client_id: AtomicU64::new(1),
            next_stream_gen: AtomicU64::new(1),
            confirmed_stream_gen: AtomicU64::new(0),
            active_streams: AtomicU32::new(0),
            lifecycle_lock: AsyncMutex::new(()),
            streams: Mutex::new(HashMap::new()),
        });
        let display_path = socket_path.display().to_string();
        let handler = Arc::new(CameraClientHandler {
            shared: Arc::clone(&shared),
        });
        let dbus_server = P2pDbusServer::start(
            socket_path,
            AuthMode::External,
            CAMERA_OBJECT_PATH,
            &tokio::runtime::Handle::current(),
            handler,
        )
        .map_err(|e| format!("start CameraServer P2P D-Bus {display_path}: {e}"))?;
        info!("CameraServer P2P D-Bus listening on {display_path}");
        Ok(Self {
            dbus_server,
            shared,
        })
    }

    pub fn on_cpu_frame(&self, meta: NativeCpuFrameMeta, y: &[u8], u: &[u8], v: &[u8]) {
        self.shared.dispatch_cpu_frame(meta, y, u, v);
    }

    pub fn update_stream_transform(&self, camera_index: u32, rotation_deg: u32, mirror_h: bool) {
        self.shared
            .update_hw_transform(camera_index, rotation_deg, mirror_h);
    }

    pub fn report_stream_error(&self, camera_index: u32, mode: u32, error: CameraError) {
        self.shared.report_stream_error(camera_index, mode, error);
    }

    pub fn current_stream_generation(&self) -> u64 {
        self.shared.confirmed_stream_gen.load(Ordering::Acquire)
    }

    pub async fn force_stop_streams_up_to(&self, max_gen: u64, error: Option<CameraError>) {
        self.shared.force_stop_streams_up_to(max_gen, error).await;
    }

    pub fn active_stream_count(&self) -> u32 {
        self.shared.active_streams.load(Ordering::Acquire)
    }

    pub async fn shutdown(&self) {
        if tokio::time::timeout(SHUTDOWN_TIMEOUT, self.dbus_server.shutdown())
            .await
            .is_err()
        {
            warn!("CameraServer P2P D-Bus shutdown timed out");
        }
        let leftover: Vec<(StreamKey, ActiveStreamEntry<T>)> =
            lock_unpoison(&self.shared.streams).drain().collect();
        for (key, mut entry) in leftover {
            if tokio::time::timeout(SHUTDOWN_TIMEOUT, self.shared.host.stop_stream(key.0, key.1))
                .await
                .is_err()
            {
                warn!(
                    "CameraServer stop_stream({}, {}) timed out during shutdown; quarantining HW handle to prevent ANativeWindow UAF",
                    key.0, key.1
                );
                if let Some(hw_handle) = entry.hw_handle.take() {
                    static QUARANTINED_HW: OnceLock<Mutex<Vec<Box<dyn HwStreamHandle>>>> =
                        OnceLock::new();
                    lock_unpoison(QUARANTINED_HW.get_or_init(|| Mutex::new(Vec::new())))
                        .push(hw_handle);
                }
            }
            drop(entry);
        }
        self.shared.update_active_count(0);
    }
}
