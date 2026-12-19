//! Host Android camera service (`libasl.camera.so`) bridging Sentry `/dev/video0..N` V4L2
//! capture clients to CameraX (`ImageAnalysis` CPU `memfd` + `Preview` HW zero-copy AHB pool).

pub mod bridge;
pub(crate) mod client;
pub mod conn;
pub mod hw_pool;
#[cfg(target_os = "android")]
mod hw_worker;
pub mod protocol;
pub mod server;
#[cfg(test)]
mod tests;

#[cfg(target_os = "android")]
uniffi::setup_scaffolding!();

#[cfg(target_os = "android")]
pub use android_api::{CameraCallbacks, CameraError, NativeCameraSession};
#[cfg(target_os = "android")]
pub use bridge::NativeCameraCommand;
#[cfg(target_os = "android")]
pub use protocol::{NativeCameraDeviceInfo, NativeCameraSize, NativeCpuFrameMeta};

#[cfg(target_os = "android")]
mod android_api {
    use std::path::PathBuf;
    use std::sync::{Arc, Once, PoisonError, RwLock};

    use asl_media::ahb_pool::{AhbPoolSender, AndroidAhbTransport};

    use crate::bridge::{CameraCommandBridge, NativeCameraCommand};
    use crate::hw_worker::{AndroidHwStream, HwStreamConfig};
    use crate::protocol::{NativeCameraDeviceInfo, NativeCpuFrameMeta};
    use crate::server::{
        ActiveStreamsCallback, CameraServer, HwFrameSink, HwStartParams, HwStreamFactory,
        HwStreamHandle,
    };

    static LOG_INIT: Once = Once::new();

    #[derive(Debug, thiserror::Error, uniffi::Error)]
    #[uniffi(flat_error)]
    pub enum CameraError {
        #[error("{0}")]
        Failed(String),
    }

    #[uniffi::export(with_foreign)]
    pub trait CameraCallbacks: Send + Sync {
        /// Fired on `0 <-> >0` active camera stream transitions so `CameraTrade` updates `isIdle`.
        fn on_active_streams_changed(&self, active_count: u32);
    }

    impl HwStreamHandle for AndroidHwStream {
        fn window_ptr(&self) -> u64 {
            AndroidHwStream::window_ptr(self)
        }

        fn update_transform(&self, rotation_deg: u32, mirror_h: bool) {
            AndroidHwStream::update_transform(self, rotation_deg, mirror_h);
        }
    }

    struct AndroidHwStreamFactory;

    impl HwStreamFactory<AndroidAhbTransport> for AndroidHwStreamFactory {
        fn start_hw_stream(
            &self,
            params: HwStartParams,
            ahb_sender: Arc<AhbPoolSender<AndroidAhbTransport>>,
            on_frame: HwFrameSink<AndroidAhbTransport>,
        ) -> Result<Box<dyn HwStreamHandle>, String> {
            let cfg = HwStreamConfig {
                camera_index: params.camera_index,
                dst_width: params.width,
                dst_height: params.height,
                initial_rotation_deg: params.initial_rotation_deg,
                initial_mirror_h: params.initial_mirror_h,
            };
            AndroidHwStream::start(cfg, ahb_sender, on_frame)
                .map(|stream| Box::new(stream) as Box<dyn HwStreamHandle>)
        }
    }

    #[derive(uniffi::Object)]
    pub struct NativeCameraSession {
        bridge: Arc<CameraCommandBridge>,
        server: RwLock<Option<Arc<CameraServer<AndroidAhbTransport>>>>,
    }

    impl NativeCameraSession {
        fn current_server(&self) -> Option<Arc<CameraServer<AndroidAhbTransport>>> {
            self.server
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }
    }

    #[uniffi::export(async_runtime = "tokio")]
    impl NativeCameraSession {
        #[uniffi::constructor]
        pub async fn open(
            socket_path: String,
            devices: Vec<NativeCameraDeviceInfo>,
            callbacks: Arc<dyn CameraCallbacks>,
        ) -> Result<Arc<Self>, CameraError> {
            LOG_INIT.call_once(|| {
                android_logger::init_once(
                    android_logger::Config::default()
                        .with_max_level(log::LevelFilter::Info)
                        .with_tag("AslCamera"),
                );
            });
            let bridge = Arc::new(CameraCommandBridge::new());
            let on_active_changed: ActiveStreamsCallback = Arc::new(move |count| {
                callbacks.on_active_streams_changed(count);
            });
            let server = CameraServer::start(
                PathBuf::from(socket_path),
                devices,
                Arc::clone(&bridge),
                Arc::new(AndroidAhbTransport),
                Arc::new(AndroidHwStreamFactory),
                on_active_changed,
            )
            .map_err(CameraError::Failed)?;

            Ok(Arc::new(Self {
                bridge,
                server: RwLock::new(Some(Arc::new(server))),
            }))
        }

        /// Suspends until the next CameraX lifecycle command arrives, or `None` on shutdown.
        pub async fn next_command(&self) -> Option<NativeCameraCommand> {
            self.bridge.next().await
        }

        /// Completes a pending `StartStream` or `StopStream` command (`0` = OK, negative errno).
        pub fn complete_command(&self, request_id: u64, status: i32) {
            self.bridge.complete(request_id, status);
        }

        /// Delivers one rewound Android `YUV_420_888` frame zero-copy from CameraX `ImageAnalysis`.
        pub fn on_cpu_frame(&self, meta: NativeCpuFrameMeta, y: &[u8], u: &[u8], v: &[u8]) {
            if let Some(srv) = self.current_server() {
                srv.on_cpu_frame(meta, y, u, v);
            }
        }

        /// Updates live orientation rotation and horizontal mirroring for an active `HW_AHB` stream.
        pub fn update_stream_transform(
            &self,
            camera_index: u32,
            rotation_deg: u32,
            mirror_h: bool,
        ) {
            if let Some(srv) = self.current_server() {
                srv.update_stream_transform(camera_index, rotation_deg, mirror_h);
            }
        }

        /// Emits `CAM_EVT_ERROR` to subscribers of `(camera_index, mode)` or all streams when
        /// `camera_index == u32::MAX` (for example on Android FGS camera lease revocation).
        pub fn report_stream_error(&self, camera_index: u32, mode: u32, neg_errno: i32) {
            if let Some(srv) = self.current_server() {
                srv.report_stream_error(camera_index, mode, neg_errno);
            }
        }

        /// Signals that the Kotlin command actor exited, unblocking any waiting lifecycle RPCs.
        pub fn host_closed(&self) {
            self.bridge.close();
        }

        /// Returns the number of currently active `(camera_index, mode)` pipelines.
        pub fn active_stream_count(&self) -> u32 {
            self.current_server()
                .map_or(0, |srv| srv.active_stream_count())
        }

        /// Closes the command bridge, stops all clients, releases HW workers, and unlinks the socket.
        pub async fn shutdown(&self) {
            let server = self
                .server
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(srv) = server {
                srv.shutdown().await;
            } else {
                self.bridge.close();
            }
        }
    }
}
