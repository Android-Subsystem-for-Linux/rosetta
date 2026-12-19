//! Standalone host test server for Go `godbus` <-> Rust `zbus` camera interop tests.

use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::Arc;

use asl_camera::protocol::{
    CameraError, CameraHost, NativeCameraDeviceInfo, NativeCameraSize, NativeCpuFrameMeta,
};
use asl_camera::server::{
    CameraServer, HwFrameSink, HwStartParams, HwStreamFactory, HwStreamHandle,
};
use asl_dbus_contracts::camera::CAM_FACING_BACK;
use asl_media::ahb_pool::{AhbBufferMeta, AhbPoolSender, AhbTransport};

struct InteropAhbTransport;

impl AhbTransport for InteropAhbTransport {
    type Handle = u64;

    fn describe(&self, _handle: &Self::Handle) -> AhbBufferMeta {
        AhbBufferMeta {
            width: 640,
            height: 480,
            format: 1,
            usage: 0x300,
        }
    }

    fn send_handle(&self, _side_fd: std::os::fd::RawFd, _handle: &Self::Handle) -> io::Result<()> {
        Ok(())
    }

    fn recv_handle(&self, _side_fd: std::os::fd::RawFd) -> io::Result<Self::Handle> {
        Ok(0)
    }
}

struct InteropHwFactory;

impl HwStreamFactory<InteropAhbTransport> for InteropHwFactory {
    fn start_hw_stream(
        &self,
        _params: HwStartParams,
        _ahb_sender: Arc<AhbPoolSender<InteropAhbTransport>>,
        _on_frame: HwFrameSink<InteropAhbTransport>,
    ) -> Result<Box<dyn HwStreamHandle>, String> {
        Err("HW AHB unsupported in host interop test".to_owned())
    }
}

struct InteropCameraHost;

#[async_trait::async_trait]
impl CameraHost for InteropCameraHost {
    fn on_active_streams_changed(&self, _active_count: u32) {}

    async fn start_stream(
        &self,
        _camera_index: u32,
        _mode: u32,
        _width: u32,
        _height: u32,
        _fps: u32,
        _surface_window: u64,
    ) -> Result<(), CameraError> {
        Ok(())
    }

    async fn stop_stream(&self, _camera_index: u32, _mode: u32) {}
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let sock_path = PathBuf::from(std::env::args().nth(1).expect("socket path arg"));
    let devices = vec![NativeCameraDeviceInfo {
        camera_index: 0,
        facing: CAM_FACING_BACK,
        sensor_orientation: 90,
        min_width: 320,
        min_height: 240,
        max_width: 1920,
        max_height: 1080,
        supports_hw_zero_copy: false,
        name: "Interop Back Camera".to_owned(),
        sizes: vec![
            NativeCameraSize {
                width: 1280,
                height: 720,
                max_fps: 60,
            },
            NativeCameraSize {
                width: 640,
                height: 480,
                max_fps: 30,
            },
        ],
    }];

    let srv = Arc::new(
        CameraServer::start(
            sock_path,
            devices,
            Arc::new(InteropCameraHost),
            Arc::new(InteropAhbTransport),
            Arc::new(InteropHwFactory),
        )
        .expect("start camera interop server"),
    );
    println!("READY");
    let _ = io::stdout().flush();

    let srv_cmd = Arc::clone(&srv);
    let _ = tokio::task::spawn_blocking(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            match line.trim() {
                "PUSH_CPU_FRAME" => {
                    let y = vec![0x55u8; 640 * 480];
                    let u = vec![0x80u8; 320 * 240];
                    let v = vec![0x90u8; 320 * 240];
                    srv_cmd.on_cpu_frame(
                        NativeCpuFrameMeta {
                            camera_index: 0,
                            stride_y: 640,
                            stride_u: 320,
                            stride_v: 320,
                            uv_pixel_stride: 1,
                            src_width: 640,
                            src_height: 480,
                            rotation_deg: 0,
                            mirror_h: false,
                            timestamp_ns: 987_654_321,
                        },
                        &y,
                        &u,
                        &v,
                    );
                }
                "PUSH_EACCES" => {
                    srv_cmd.report_stream_error(
                        0,
                        0,
                        CameraError::PermissionDenied {
                            reason: "revoked".to_owned(),
                        },
                    );
                }
                "QUIT" => break,
                _ => {}
            }
        }
    })
    .await;

    srv.shutdown().await;
}
