//! Host Android camera service (`libasl.camera.so`) bridging Sentry `/dev/video0..N` V4L2
//! capture clients over P2P D-Bus (`dev.asl.Camera1`) to CameraX (`ImageAnalysis` CPU `memfd`
//! + `Preview` HW zero-copy AHB pool).

pub(crate) mod client;
mod dbus_service;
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
pub use android_api::NativeCameraSession;
#[cfg(target_os = "android")]
pub use protocol::{
    CameraError, CameraHost, NativeCameraDeviceInfo, NativeCameraSize, NativeCpuFrameMeta,
};

#[cfg(target_os = "android")]
mod android_api {
    use std::path::PathBuf;
    use std::sync::{Arc, Once, RwLock};

    use asl_foundation::sync::RwLockUnpoisonExt;
    use asl_media::ahb_pool::{AhbPoolSender, AndroidAhbTransport};

    use crate::hw_worker::{AndroidHwStream, HwStreamConfig};
    use crate::protocol::{CameraError, CameraHost, NativeCameraDeviceInfo, NativeCpuFrameMeta};
    use crate::server::{
        CameraServer, HwFrameSink, HwStartParams, HwStreamFactory, HwStreamHandle,
    };

    static LOG_INIT: Once = Once::new();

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
        server: RwLock<Option<Arc<CameraServer<AndroidAhbTransport>>>>,
    }

    impl NativeCameraSession {
        fn current_server(&self) -> Option<Arc<CameraServer<AndroidAhbTransport>>> {
            self.server.read_unpoison().clone()
        }
    }

    #[uniffi::export(async_runtime = "tokio")]
    impl NativeCameraSession {
        #[uniffi::constructor]
        pub async fn open(
            socket_path: String,
            devices: Vec<NativeCameraDeviceInfo>,
            host: Arc<dyn CameraHost>,
        ) -> Result<Arc<Self>, CameraError> {
            LOG_INIT.call_once(|| {
                android_logger::init_once(
                    android_logger::Config::default()
                        .with_max_level(log::LevelFilter::Info)
                        .with_tag("AslCamera"),
                );
            });
            let server = CameraServer::start(
                PathBuf::from(socket_path),
                devices,
                host,
                Arc::new(AndroidAhbTransport),
                Arc::new(AndroidHwStreamFactory),
            )
            .map_err(|reason| CameraError::Io { reason })?;

            Ok(Arc::new(Self {
                server: RwLock::new(Some(Arc::new(server))),
            }))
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

        /// Emits `StreamError` to subscribers of `(camera_index, mode)` or all streams when
        /// `camera_index == u32::MAX` (for example on Android FGS camera lease revocation).
        pub fn report_stream_error(&self, camera_index: u32, mode: u32, error: CameraError) {
            if let Some(srv) = self.current_server() {
                srv.report_stream_error(camera_index, mode, error);
            }
        }

        /// Returns the monotonic generation of the most recently confirmed active stream.
        pub fn current_stream_generation(&self) -> u64 {
            self.current_server()
                .map_or(0, |srv| srv.current_stream_generation())
        }

        /// Drops all active streams confirmed at or before `max_generation` after the Kotlin host
        /// has torn down CameraX (e.g. on FGS revocation), preventing zombie stream entries.
        pub async fn force_stop_streams_up_to(&self, max_generation: u64) {
            if let Some(srv) = self.current_server() {
                srv.force_stop_streams_up_to(max_generation, None).await;
            }
        }

        /// Returns the number of currently active `(camera_index, mode)` pipelines.
        pub fn active_stream_count(&self) -> u32 {
            self.current_server()
                .map_or(0, |srv| srv.active_stream_count())
        }

        /// Stops all clients, releases HW workers, drops `Arc<dyn CameraHost>`, and unlinks the socket.
        pub async fn shutdown(&self) {
            let server = self.server.write_unpoison().take();
            if let Some(srv) = server {
                srv.shutdown().await;
            }
        }
    }
}
