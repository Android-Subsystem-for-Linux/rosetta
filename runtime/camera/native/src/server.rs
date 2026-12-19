//! Multi-client fanout host camera server (`<dataDir>/run/camera/camera`, `SOCK_SEQPACKET`).
//!
//! Serves `CAM_CMD_LIST_CAMERAS` purely from cached startup metadata without opening Android
//! camera hardware, fans out active `(camera_index, mode)` streams across concurrent clients,
//! drives zero-allocation `libyuv` CPU conversions directly into pre-mapped sealed `memfd` slots,
//! and manages cross-process AHB leases via [`asl_media::ahb_pool::AhbPoolSender`].

use std::collections::{HashMap, VecDeque};
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use asl_abi_camera::{
    CAM_FACING_FRONT, CAM_PIXFMT_NV12, CAM_STREAM_MODE_CPU_MEMFD, CAM_STREAM_MODE_HW_AHB,
};
use asl_libyuv::{CameraConvertScratch, RotationMode, YuvPlane};
use asl_media::ahb_pool::{AhbPoolSender, AhbTransport};
use asl_media::async_seqpacket::bind_async_listener;
use asl_media::sync::lock_unpoison;
use log::{info, warn};
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};
use tokio::task::JoinHandle;

use crate::bridge::{CameraCommandBridge, NativeCameraCommand};
use crate::client::{ClientStream, ClientStreamInner};
use crate::conn::{OutboundPacket, accept_loop};
use crate::hw_pool::{HwFrameRef, HwLeaseTracker, LeasedFrameInfo};
use crate::protocol::{
    LINUX_EBUSY, LINUX_EINVAL, LINUX_ENODEV, LINUX_ENOENT, LINUX_EOPNOTSUPP, MAX_CLIENT_SLOTS,
    NativeCameraDeviceInfo, NativeCpuFrameMeta, StreamKey, expected_frame_bytes,
    io_error_to_neg_errno, pixfmt_to_libyuv,
};
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

/// Callback invoked whenever total active camera streams transition (`0 <-> >0`).
pub type ActiveStreamsCallback = Arc<dyn Fn(u32) + Send + Sync>;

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

/// Parameters parsed from `CAM_CMD_START_STREAM` for registering a client subscriber.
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

pub(crate) struct ServerShared<T: AhbTransport> {
    pub(crate) devices: Vec<NativeCameraDeviceInfo>,
    pub(crate) bridge: Arc<CameraCommandBridge>,
    pub(crate) ahb_sender: Arc<AhbPoolSender<T>>,
    pub(crate) lease_tracker: Arc<HwLeaseTracker<T>>,
    hw_factory: Arc<dyn HwStreamFactory<T>>,
    on_active_changed: ActiveStreamsCallback,
    next_client_id: AtomicU64,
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
    ) -> Result<u64, i32> {
        self.ahb_sender
            .add_peer(ctrl_fd, side_fd)
            .map_err(|e| io_error_to_neg_errno(&e))
    }

    pub(crate) fn lease_client_slot(
        &self,
        client: &ClientStream<T>,
        slot_index: u32,
        peer_id: u64,
    ) -> Result<LeasedFrameInfo, i32> {
        let Some(frame) = client.held_hw_frame(slot_index) else {
            return Err(-LINUX_ENOENT);
        };
        self.lease_tracker
            .lease_frame(&self.ahb_sender, peer_id, &frame)
    }

    pub(crate) async fn start_client_stream(
        self: &Arc<Self>,
        client_id: u64,
        params: ClientStartParams,
        out_tx: mpsc::UnboundedSender<OutboundPacket>,
    ) -> Result<Arc<ClientStream<T>>, i32> {
        let device = self.validate_start_params(params)?;
        let output_format = pixfmt_to_libyuv(params.pixfmt).ok_or(-LINUX_EINVAL)?;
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
            out_tx,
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
        let status = self
            .bridge
            .request(|request_id| NativeCameraCommand::StartStream {
                request_id,
                camera_index: params.camera_index,
                mode: params.mode,
                width: params.width,
                height: params.height,
                fps: params.fps.max(1),
                surface_window,
            })
            .await;
        if status != 0 {
            drop(hw_handle);
            return Err(status);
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
            let _ = self
                .bridge
                .request(|request_id| NativeCameraCommand::StopStream {
                    request_id,
                    camera_index: client.key.0,
                    mode: client.key.1,
                })
                .await;
            drop(entry);
            let remaining = lock_unpoison(&self.streams).len() as u32;
            self.update_active_count(remaining);
        }
    }

    pub(crate) fn dispatch_cpu_frame(
        &self,
        meta: NativeCpuFrameMeta,
        y: &[u8],
        u: &[u8],
        v: &[u8],
    ) {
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

    pub(crate) fn dispatch_hw_frame(
        &self,
        camera_index: u32,
        frame: &HwFrameRef<T>,
        timestamp_ns: i64,
    ) {
        let subscribers = self.snapshot_subscribers((camera_index, CAM_STREAM_MODE_HW_AHB));
        for sub in subscribers {
            sub.deliver_hw_frame(frame, timestamp_ns);
        }
    }

    pub(crate) fn update_hw_transform(&self, camera_index: u32, rotation_deg: u32, mirror_h: bool) {
        if let Some(entry) =
            lock_unpoison(&self.streams).get(&(camera_index, CAM_STREAM_MODE_HW_AHB))
            && let Some(ref handle) = entry.hw_handle
        {
            handle.update_transform(rotation_deg, mirror_h);
        }
    }

    pub(crate) fn report_stream_error(&self, camera_index: u32, mode: u32, neg_errno: i32) {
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
            sub.send_error(neg_errno);
        }
    }

    fn validate_start_params(
        &self,
        params: ClientStartParams,
    ) -> Result<NativeCameraDeviceInfo, i32> {
        let Some(dev) = self
            .devices
            .iter()
            .find(|d| d.camera_index == params.camera_index)
            .cloned()
        else {
            return Err(-LINUX_ENODEV);
        };
        if params.width == 0 || params.height == 0 {
            return Err(-LINUX_EINVAL);
        }
        match params.mode {
            CAM_STREAM_MODE_CPU_MEMFD => Ok(dev),
            CAM_STREAM_MODE_HW_AHB => {
                if !dev.supports_hw_zero_copy {
                    return Err(-LINUX_EOPNOTSUPP);
                }
                if params.pixfmt != CAM_PIXFMT_NV12 {
                    return Err(-LINUX_EINVAL);
                }
                Ok(dev)
            }
            _ => Err(-LINUX_EINVAL),
        }
    }

    fn prepare_hw_handle(
        self: &Arc<Self>,
        params: ClientStartParams,
        device: &NativeCameraDeviceInfo,
    ) -> Result<Option<Box<dyn HwStreamHandle>>, i32> {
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
                -LINUX_EBUSY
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
            (self.on_active_changed)(new_count);
        }
    }
}

/// Running host camera IPC server.
pub struct CameraServer<T: AhbTransport> {
    socket_path: PathBuf,
    stop_tx: watch::Sender<bool>,
    accept_task: AsyncMutex<Option<JoinHandle<()>>>,
    shared: Arc<ServerShared<T>>,
}

impl<T: AhbTransport> CameraServer<T> {
    /// Starts the async `SOCK_SEQPACKET` camera server on the active Tokio runtime.
    pub fn start(
        socket_path: PathBuf,
        devices: Vec<NativeCameraDeviceInfo>,
        bridge: Arc<CameraCommandBridge>,
        transport: Arc<T>,
        hw_factory: Arc<dyn HwStreamFactory<T>>,
        on_active_changed: ActiveStreamsCallback,
    ) -> Result<Self, String> {
        let listener = bind_async_listener(&socket_path)?;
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
            bridge,
            ahb_sender,
            lease_tracker,
            hw_factory,
            on_active_changed,
            next_client_id: AtomicU64::new(1),
            active_streams: AtomicU32::new(0),
            lifecycle_lock: AsyncMutex::new(()),
            streams: Mutex::new(HashMap::new()),
        });
        let (stop_tx, stop_rx) = watch::channel(false);
        let accept_task = tokio::spawn(accept_loop(listener, stop_rx, Arc::clone(&shared)));
        info!("CameraServer listening on {}", socket_path.display());
        Ok(Self {
            socket_path,
            stop_tx,
            accept_task: AsyncMutex::new(Some(accept_task)),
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

    pub fn report_stream_error(&self, camera_index: u32, mode: u32, neg_errno: i32) {
        self.shared
            .report_stream_error(camera_index, mode, neg_errno);
    }

    pub fn active_stream_count(&self) -> u32 {
        self.shared.active_streams.load(Ordering::Acquire)
    }

    pub async fn shutdown(&self) {
        let _ = self.stop_tx.send(true);
        if let Some(mut handle) = self.accept_task.lock().await.take()
            && tokio::time::timeout(SHUTDOWN_TIMEOUT, &mut handle)
                .await
                .is_err()
        {
            warn!("CameraServer accept loop shutdown timed out; aborting");
            handle.abort();
            let _ = handle.await;
        }
        let leftover: Vec<ActiveStreamEntry<T>> = lock_unpoison(&self.shared.streams)
            .drain()
            .map(|(_, e)| e)
            .collect();
        drop(leftover);
        self.shared.update_active_count(0);
        self.shared.bridge.close();
        let _ = std::fs::remove_file(&self.socket_path);
    }
}
