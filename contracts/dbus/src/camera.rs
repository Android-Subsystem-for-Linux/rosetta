//! Canonical `dev.asl.Camera1` P2P D-Bus contract between Sentry `/dev/video0..N`
//! V4L2 capture devices and host `CameraTrade`.

#![expect(
    clippy::too_many_arguments,
    reason = "D-Bus method and signal signatures flatten wire fields per contract"
)]

use std::sync::Arc;

use zbus::{OwnedFd as ZbusOwnedFd, object_server::SignalEmitter};

pub const CAMERA_OBJECT_PATH: &str = "/dev/asl/Camera";
pub const CAMERA_INTERFACE_NAME: &str = "dev.asl.Camera1";

pub const CAM_FACING_BACK: u32 = 0;
pub const CAM_FACING_FRONT: u32 = 1;
pub const CAM_FACING_EXTERNAL: u32 = 2;

pub const CAM_PIXFMT_NV12: u32 = 1;
pub const CAM_PIXFMT_YU12: u32 = 2;
pub const CAM_PIXFMT_YUYV: u32 = 3;

pub const CAM_STREAM_MODE_CPU_MEMFD: u32 = 0;
pub const CAM_STREAM_MODE_HW_AHB: u32 = 1;

pub const CAM_CAP_FLAG_HW_ZERO_COPY: u32 = 1 << 0;

/// `(width, height, max_fps)`
pub type CameraSizeWire = (u32, u32, u32);

/// `(camera_index, facing, sensor_orientation, max_width, max_height, min_width, min_height, flags, name, sizes)`
pub type CameraDeviceWire = (
    u32,
    u32,
    u32,
    u32,
    u32,
    u32,
    u32,
    u32,
    String,
    Vec<CameraSizeWire>,
);

/// `(pool_id, buf_id, generation, width, height)`
pub type CameraLeaseWire = (u64, u64, u64, u32, u32);

#[async_trait::async_trait]
pub trait CameraService: Send + Sync + 'static {
    async fn list_cameras(&self) -> asl_dbus::Result<Vec<CameraDeviceWire>>;

    async fn attach_ahb_consumer(
        &self,
        ctrl_fd: ZbusOwnedFd,
        side_fd: ZbusOwnedFd,
    ) -> asl_dbus::Result<u64>;

    async fn start_stream(
        &self,
        camera_index: u32,
        mode: u32,
        pixfmt: u32,
        width: u32,
        height: u32,
        fps: u32,
        num_slots: u32,
    ) -> asl_dbus::Result<()>;

    async fn register_slot(
        &self,
        slot_index: u32,
        size: u32,
        memfd: ZbusOwnedFd,
    ) -> asl_dbus::Result<()>;

    async fn queue_slot(&self, slot_index: u32) -> asl_dbus::Result<()>;

    async fn lease_slot(&self, slot_index: u32, peer_id: u64) -> asl_dbus::Result<CameraLeaseWire>;

    async fn stop_stream(&self) -> asl_dbus::Result<()>;
}

/// Thin `zbus` interface adapter delegating to [`CameraService`].
/// Also generates [`CameraProxy`] and exports introspection XML for `dbus-codegen-go`.
pub struct CameraInterface(Option<Arc<dyn CameraService>>);

impl CameraInterface {
    pub fn new(service: Arc<dyn CameraService>) -> Self {
        Self(Some(service))
    }

    pub(crate) fn introspect_stub() -> Self {
        Self(None)
    }

    fn svc(&self) -> &dyn CameraService {
        self.0
            .as_deref()
            .expect("CameraInterface introspect stub invoked at runtime")
    }
}

#[zbus::interface(
    name = "dev.asl.Camera1",
    proxy(
        default_service = "dev.asl.Camera1",
        default_path = "/dev/asl/Camera",
        async_name = "CameraProxy",
    )
)]
impl CameraInterface {
    #[zbus(out_args("devices"))]
    async fn list_cameras(&self) -> asl_dbus::Result<Vec<CameraDeviceWire>> {
        self.svc().list_cameras().await
    }

    #[zbus(out_args("peer_id"))]
    async fn attach_ahb_consumer(
        &self,
        ctrl_fd: ZbusOwnedFd,
        side_fd: ZbusOwnedFd,
    ) -> asl_dbus::Result<u64> {
        self.svc().attach_ahb_consumer(ctrl_fd, side_fd).await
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
        self.svc()
            .start_stream(camera_index, mode, pixfmt, width, height, fps, num_slots)
            .await
    }

    async fn register_slot(
        &self,
        slot_index: u32,
        size: u32,
        memfd: ZbusOwnedFd,
    ) -> asl_dbus::Result<()> {
        self.svc().register_slot(slot_index, size, memfd).await
    }

    async fn queue_slot(&self, slot_index: u32) -> asl_dbus::Result<()> {
        self.svc().queue_slot(slot_index).await
    }

    #[zbus(out_args("pool_id", "buf_id", "generation", "width", "height"))]
    async fn lease_slot(
        &self,
        slot_index: u32,
        peer_id: u64,
    ) -> asl_dbus::Result<(u64, u64, u64, u32, u32)> {
        self.svc().lease_slot(slot_index, peer_id).await
    }

    async fn stop_stream(&self) -> asl_dbus::Result<()> {
        self.svc().stop_stream().await
    }

    #[zbus(signal)]
    pub async fn frame_ready(
        emitter: &SignalEmitter<'_>,
        slot_index: u32,
        bytes_used: u32,
        width: u32,
        height: u32,
        stride_y: u32,
        stride_uv: u32,
        uv_offset: u32,
        sequence: u32,
        timestamp_ns: i64,
        pool_id: u64,
        buf_id: u64,
        generation: u64,
        fence: Vec<ZbusOwnedFd>,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn stream_error(emitter: &SignalEmitter<'_>, error_name: String) -> zbus::Result<()>;
}
