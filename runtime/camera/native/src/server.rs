//! Multi-client fanout host camera P2P D-Bus server (`dev.asl.Camera1` at
//! `<dataDir>/run/camera/camera`).
//!
//! Serves `ListCameras` purely from cached startup metadata without opening Android camera
//! hardware, fans out active `(camera_index, mode)` streams across concurrent clients,
//! drives zero-allocation `libyuv` CPU conversions directly into pre-mapped sealed `memfd` slots,
//! and manages cross-process AHB leases via [`asl_media::ahb_pool::AhbPoolSender`].

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use asl_dbus::{
    AuthMode, ClientHandler, Errno, P2pDbusServer, errno_to_dbus, errno_with_msg, io_err_to_dbus,
    opt_fd_to_vec,
};
use asl_dbus_contracts::camera::{
    CAM_FACING_FRONT, CAM_PIXFMT_NV12, CAM_STREAM_MODE_CPU_MEMFD, CAM_STREAM_MODE_HW_AHB,
    CAMERA_OBJECT_PATH, CameraDeviceWire, CameraInterface, CameraLeaseWire, CameraService,
};
use asl_libyuv::{CameraConvertScratch, RotationMode, YuvPlane};
use asl_media::ahb_pool::{AhbPoolSender, AhbTransport};
use asl_media::sync::lock_unpoison;
use log::{info, warn};
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};
use tokio::task::JoinHandle;
use zbus::{Connection, OwnedFd as ZbusOwnedFd, object_server::SignalEmitter};

use crate::client::{CameraSignal, ClientStream, ClientStreamInner};
use crate::hw_pool::{HwFrameRef, HwLeaseTracker, LeasedFrameInfo};
use crate::protocol::{
    CameraError, CameraHost, MAX_CLIENT_SLOTS, NativeCameraDeviceInfo, NativeCpuFrameMeta,
    StreamKey, devices_to_wire, expected_frame_bytes, pixfmt_to_libyuv,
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
    hw_handle: Option<Box<dyn HwStreamHandle>>,
    subscribers: HashMap<u64, Arc<ClientStream<T>>>,
}

struct ServerShared<T: AhbTransport> {
    devices: Vec<NativeCameraDeviceInfo>,
    host: Arc<dyn CameraHost>,
    ahb_sender: Arc<AhbPoolSender<T>>,
    lease_tracker: Arc<HwLeaseTracker<T>>,
    hw_factory: Arc<dyn HwStreamFactory<T>>,
    next_client_id: AtomicU64,
    active_streams: AtomicU32,
    lifecycle_lock: AsyncMutex<()>,
    streams: Mutex<HashMap<StreamKey, ActiveStreamEntry<T>>>,
}

impl<T: AhbTransport> ServerShared<T> {
    fn alloc_client_id(&self) -> u64 {
        self.next_client_id.fetch_add(1, Ordering::Relaxed)
    }

    fn attach_ahb_consumer(&self, ctrl_fd: OwnedFd, side_fd: OwnedFd) -> asl_dbus::Result<u64> {
        self.ahb_sender
            .add_peer(ctrl_fd, side_fd)
            .map_err(|e| io_err_to_dbus(&e))
    }

    fn lease_client_slot(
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

    async fn start_client_stream(
        self: &Arc<Self>,
        client_id: u64,
        params: ClientStartParams,
        signal_tx: mpsc::UnboundedSender<CameraSignal>,
    ) -> asl_dbus::Result<Arc<ClientStream<T>>> {
        let device = self.validate_start_params(params)?;
        let output_format =
            pixfmt_to_libyuv(params.pixfmt).ok_or_else(|| errno_to_dbus(Errno::EINVAL))?;
        let expected_bytes = expected_frame_bytes(params.pixfmt, params.width, params.height)?;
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
                entry.subscribers.insert(client_id, Arc::clone(&client));
                return Ok(client);
            }
        }

        let hw_handle = self.prepare_hw_handle(params, &device)?;
        let surface_window = hw_handle.as_ref().map_or(0, |h| h.window_ptr());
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
            drop(hw_handle);
            return Err(err.into_dbus_error());
        }

        let new_count = {
            let mut streams = lock_unpoison(&self.streams);
            let mut subscribers = HashMap::new();
            subscribers.insert(client_id, Arc::clone(&client));
            streams.insert(
                key,
                ActiveStreamEntry {
                    hw_handle,
                    subscribers,
                },
            );
            streams.len() as u32
        };
        self.update_active_count(new_count);
        Ok(client)
    }

    async fn stop_client_stream(&self, client: &ClientStream<T>) {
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

struct CameraClientService<T: AhbTransport> {
    shared: Arc<ServerShared<T>>,
    client_id: u64,
    active_stream: Arc<AsyncMutex<Option<Arc<ClientStream<T>>>>>,
    signal_tx: mpsc::UnboundedSender<CameraSignal>,
}

#[async_trait::async_trait]
impl<T: AhbTransport> CameraService for CameraClientService<T> {
    async fn list_cameras(&self) -> asl_dbus::Result<Vec<CameraDeviceWire>> {
        Ok(devices_to_wire(&self.shared.devices))
    }

    async fn attach_ahb_consumer(
        &self,
        ctrl_fd: ZbusOwnedFd,
        side_fd: ZbusOwnedFd,
    ) -> asl_dbus::Result<u64> {
        self.shared
            .attach_ahb_consumer(OwnedFd::from(ctrl_fd), OwnedFd::from(side_fd))
    }

    async fn start_stream(
        &self,
        camera_index: u32,
        mode: u32,
        pixfmt: u32,
        width: u32,
        height: u32,
        fps: u32,
        num_slots: u32,
    ) -> asl_dbus::Result<()> {
        let mut active = self.active_stream.lock().await;
        if active.is_some() {
            return Err(errno_to_dbus(Errno::EBUSY));
        }
        let params = ClientStartParams {
            camera_index,
            mode,
            pixfmt,
            width,
            height,
            fps,
            num_slots,
        };
        let stream = self
            .shared
            .start_client_stream(self.client_id, params, self.signal_tx.clone())
            .await?;
        *active = Some(stream);
        Ok(())
    }

    async fn register_slot(
        &self,
        slot_index: u32,
        size: u32,
        memfd: ZbusOwnedFd,
    ) -> asl_dbus::Result<()> {
        let stream = self.active_stream.lock().await.clone();
        let Some(stream) = stream else {
            return Err(errno_to_dbus(Errno::EINVAL));
        };
        let owned = OwnedFd::from(memfd);
        stream.register_cpu_slot(slot_index, size, &owned)
    }

    async fn queue_slot(&self, slot_index: u32) -> asl_dbus::Result<()> {
        let stream = self.active_stream.lock().await.clone();
        if let Some(stream) = stream {
            stream.queue_slot(slot_index);
        }
        Ok(())
    }

    async fn lease_slot(&self, slot_index: u32, peer_id: u64) -> asl_dbus::Result<CameraLeaseWire> {
        let stream = self.active_stream.lock().await.clone();
        let Some(stream) = stream else {
            return Err(errno_to_dbus(Errno::ENOENT));
        };
        let info = self
            .shared
            .lease_client_slot(&stream, slot_index, peer_id)?;
        Ok((
            info.pool_id,
            info.buf_id,
            info.generation,
            info.width,
            info.height,
        ))
    }

    async fn stop_stream(&self) -> asl_dbus::Result<()> {
        let stream = self.active_stream.lock().await.take();
        if let Some(stream) = stream {
            self.shared.stop_client_stream(&stream).await;
        }
        Ok(())
    }
}

struct CameraClientGuard<T: AhbTransport> {
    active_stream: Arc<AsyncMutex<Option<Arc<ClientStream<T>>>>>,
    signal_rx: Option<mpsc::UnboundedReceiver<CameraSignal>>,
    stop_rx: watch::Receiver<bool>,
    pump_task: Option<JoinHandle<()>>,
}

struct CameraClientHandler<T: AhbTransport> {
    shared: Arc<ServerShared<T>>,
}

impl<T: AhbTransport> ClientHandler for CameraClientHandler<T> {
    type Iface = CameraInterface;
    type Guard = CameraClientGuard<T>;

    fn on_accept(&self, stop_rx: watch::Receiver<bool>) -> (Self::Iface, Self::Guard) {
        let (signal_tx, signal_rx) = mpsc::unbounded_channel();
        let active_stream = Arc::new(AsyncMutex::new(None));
        let svc = Arc::new(CameraClientService {
            shared: Arc::clone(&self.shared),
            client_id: self.shared.alloc_client_id(),
            active_stream: Arc::clone(&active_stream),
            signal_tx,
        });
        let guard = CameraClientGuard {
            active_stream,
            signal_rx: Some(signal_rx),
            stop_rx,
            pump_task: None,
        };
        (CameraInterface::new(svc), guard)
    }

    fn on_connected(&self, guard: &mut Self::Guard, conn: Connection) {
        let Some(signal_rx) = guard.signal_rx.take() else {
            return;
        };
        let stop_rx = guard.stop_rx.clone();
        guard.pump_task = Some(tokio::spawn(run_signal_pump(conn, signal_rx, stop_rx)));
    }

    fn on_disconnected_async(
        &self,
        mut guard: Self::Guard,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            if let Some(pump) = guard.pump_task.take() {
                pump.abort();
                let _ = pump.await;
            }
            let stream = guard.active_stream.lock().await.take();
            if let Some(stream) = stream {
                self.shared.stop_client_stream(&stream).await;
            }
        })
    }
}

async fn run_signal_pump(
    conn: Connection,
    mut rx: mpsc::UnboundedReceiver<CameraSignal>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let Ok(emitter) = SignalEmitter::new(&conn, CAMERA_OBJECT_PATH) else {
        return;
    };
    loop {
        let next = tokio::select! {
            biased;
            _ = stop_rx.changed() => break,
            () = conn.closed() => break,
            next = rx.recv() => next,
        };
        let Some(sig) = next else { break };
        let res = match sig {
            CameraSignal::FrameReady {
                slot_index,
                bytes_used,
                width,
                height,
                stride_y,
                stride_uv,
                uv_offset,
                sequence,
                timestamp_ns,
                pool_id,
                buf_id,
                generation,
                fence,
            } => {
                CameraInterface::frame_ready(
                    &emitter,
                    slot_index,
                    bytes_used,
                    width,
                    height,
                    stride_y,
                    stride_uv,
                    uv_offset,
                    sequence,
                    timestamp_ns,
                    pool_id,
                    buf_id,
                    generation,
                    opt_fd_to_vec(fence),
                )
                .await
            }
            CameraSignal::Error { error_name } => {
                CameraInterface::stream_error(&emitter, error_name).await
            }
        };
        if let Err(err) = res {
            warn!("camera signal emit failed: {err}");
            break;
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
        let leftover: Vec<ActiveStreamEntry<T>> = lock_unpoison(&self.shared.streams)
            .drain()
            .map(|(_, e)| e)
            .collect();
        drop(leftover);
        self.shared.update_active_count(0);
    }
}
