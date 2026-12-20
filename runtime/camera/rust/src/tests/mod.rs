//! Host unit tests verifying `CameraServer` P2P D-Bus contracts, cached device enumeration,
//! `-EACCES` permission error propagation, multi-client CPU fanout with zero-alloc `libyuv`
//! conversion, and async `StreamError` delivery.

mod hw_tests;

use std::future::poll_fn;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use asl_dbus::Errno;
use asl_dbus_contracts::camera::{
    CAM_CAP_FLAG_HW_ZERO_COPY, CAM_FACING_BACK, CAM_FACING_FRONT, CAM_PIXFMT_NV12, CAM_PIXFMT_YU12,
    CAM_PIXFMT_YUYV, CAM_STREAM_MODE_CPU_MEMFD, CameraProxy,
};
use asl_foundation::sync::lock_unpoison;
use asl_media::ahb_pool::{AhbBufferMeta, AhbPoolSender, AhbTransport, alloc_pool_id};
use asl_media::mmap::RawMmap;
use futures_core::Stream;
use rustix::mm::ProtFlags;
use zbus::OwnedFd as ZbusOwnedFd;

use crate::hw_pool::{HW_POOL_SLOTS, UprightPool};
use crate::protocol::{
    CameraError, CameraHost, NativeCameraDeviceInfo, NativeCameraSize, NativeCpuFrameMeta,
};
use crate::server::{CameraServer, HwFrameSink, HwStartParams, HwStreamFactory, HwStreamHandle};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MockAhbHandle {
    pub(super) token: u64,
    pub(super) width: u32,
    pub(super) height: u32,
}

#[derive(Default)]
pub(super) struct MockTransport;

impl AhbTransport for MockTransport {
    type Handle = MockAhbHandle;

    fn describe(&self, handle: &Self::Handle) -> AhbBufferMeta {
        AhbBufferMeta {
            width: handle.width,
            height: handle.height,
            format: 1,
            usage: 0x300,
        }
    }

    fn send_handle(&self, side_fd: std::os::fd::RawFd, handle: &Self::Handle) -> io::Result<()> {
        let mut bytes = [0u8; 16];
        bytes[0..8].copy_from_slice(&handle.token.to_le_bytes());
        bytes[8..12].copy_from_slice(&handle.width.to_le_bytes());
        bytes[12..16].copy_from_slice(&handle.height.to_le_bytes());
        // SAFETY: `side_fd` is a valid connected socket owned by `AhbPoolSender`.
        let n = unsafe { libc::write(side_fd, bytes.as_ptr().cast(), bytes.len()) };
        if n == bytes.len() as isize {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn recv_handle(&self, side_fd: std::os::fd::RawFd) -> io::Result<Self::Handle> {
        let mut bytes = [0u8; 16];
        let mut off = 0usize;
        while off < bytes.len() {
            // SAFETY: `side_fd` is a valid connected socket owned by `AhbPoolReceiver`.
            let n =
                unsafe { libc::read(side_fd, bytes[off..].as_mut_ptr().cast(), bytes.len() - off) };
            if n <= 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "mock handle eof",
                ));
            }
            off += n as usize;
        }
        Ok(MockAhbHandle {
            token: u64::from_le_bytes(bytes[0..8].try_into().unwrap()),
            width: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            height: u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
        })
    }
}

pub(super) struct MockHwState {
    pub(super) pool: Arc<UprightPool<MockTransport>>,
    pub(super) on_frame: HwFrameSink<MockTransport>,
    pub(super) transforms: Mutex<Vec<(u32, bool)>>,
}

struct MockHwHandle {
    window_ptr: u64,
    pool_id: u64,
    pool: Arc<UprightPool<MockTransport>>,
    ahb_sender: Arc<AhbPoolSender<MockTransport>>,
    state: Arc<MockHwState>,
}

impl HwStreamHandle for MockHwHandle {
    fn window_ptr(&self) -> u64 {
        self.window_ptr
    }

    fn update_transform(&self, rotation_deg: u32, mirror_h: bool) {
        lock_unpoison(&self.state.transforms).push((rotation_deg, mirror_h));
    }
}

impl Drop for MockHwHandle {
    fn drop(&mut self) {
        for buf_id in self.pool.slot_buf_ids() {
            self.ahb_sender.unregister_buffer(self.pool_id, buf_id);
        }
    }
}

#[derive(Default)]
pub(super) struct MockHwFactory {
    last: Mutex<Option<Arc<MockHwState>>>,
}

impl MockHwFactory {
    pub(super) fn take_last(&self) -> Arc<MockHwState> {
        lock_unpoison(&self.last)
            .clone()
            .expect("MockHwFactory stream started")
    }
}

impl HwStreamFactory<MockTransport> for MockHwFactory {
    fn start_hw_stream(
        &self,
        params: HwStartParams,
        ahb_sender: Arc<AhbPoolSender<MockTransport>>,
        on_frame: HwFrameSink<MockTransport>,
    ) -> Result<Box<dyn HwStreamHandle>, String> {
        let pool_id = alloc_pool_id();
        let handles: Vec<MockAhbHandle> = (0..HW_POOL_SLOTS)
            .map(|i| MockAhbHandle {
                token: 1000 + i as u64,
                width: params.width,
                height: params.height,
            })
            .collect();
        let pool = UprightPool::new(pool_id, handles, params.width, params.height);
        let state = Arc::new(MockHwState {
            pool: Arc::clone(&pool),
            on_frame,
            transforms: Mutex::new(vec![(params.initial_rotation_deg, params.initial_mirror_h)]),
        });
        *lock_unpoison(&self.last) = Some(Arc::clone(&state));
        Ok(Box::new(MockHwHandle {
            window_ptr: 0xDEAD_BEEF,
            pool_id,
            pool,
            ahb_sender,
            state,
        }))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RecordedHostCall {
    Start {
        camera_index: u32,
        mode: u32,
        surface_window: u64,
    },
    Stop {
        camera_index: u32,
        mode: u32,
    },
}

pub(super) struct MockCameraHost {
    pub(super) transitions: Mutex<Vec<u32>>,
    pub(super) calls: Mutex<Vec<RecordedHostCall>>,
    pub(super) start_result: Mutex<Result<(), CameraError>>,
    pub(super) expected_window: Option<u64>,
}

impl MockCameraHost {
    pub(super) fn ok(expected_window: Option<u64>) -> Arc<Self> {
        Arc::new(Self {
            transitions: Mutex::new(Vec::new()),
            calls: Mutex::new(Vec::new()),
            start_result: Mutex::new(Ok(())),
            expected_window,
        })
    }

    pub(super) fn failing(err: CameraError) -> Arc<Self> {
        Arc::new(Self {
            transitions: Mutex::new(Vec::new()),
            calls: Mutex::new(Vec::new()),
            start_result: Mutex::new(Err(err)),
            expected_window: None,
        })
    }
}

#[async_trait::async_trait]
impl CameraHost for MockCameraHost {
    fn on_active_streams_changed(&self, active_count: u32) {
        lock_unpoison(&self.transitions).push(active_count);
    }

    async fn start_stream(
        &self,
        camera_index: u32,
        mode: u32,
        _width: u32,
        _height: u32,
        _fps: u32,
        surface_window: u64,
    ) -> Result<(), CameraError> {
        if let Some(exp) = self.expected_window {
            assert_eq!(surface_window, exp);
        }
        lock_unpoison(&self.calls).push(RecordedHostCall::Start {
            camera_index,
            mode,
            surface_window,
        });
        lock_unpoison(&self.start_result).clone()
    }

    async fn stop_stream(&self, camera_index: u32, mode: u32) {
        lock_unpoison(&self.calls).push(RecordedHostCall::Stop { camera_index, mode });
    }
}

pub(super) fn temp_socket_path(label: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let id = SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "asl-cam-test-{label}-{}-{id}.sock",
        std::process::id()
    ))
}

pub(super) fn sample_devices() -> Vec<NativeCameraDeviceInfo> {
    vec![
        NativeCameraDeviceInfo {
            camera_index: 0,
            facing: CAM_FACING_BACK,
            sensor_orientation: 90,
            min_width: 320,
            min_height: 240,
            max_width: 1920,
            max_height: 1080,
            supports_hw_zero_copy: true,
            name: "ASL Back Camera".into(),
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
        },
        NativeCameraDeviceInfo {
            camera_index: 1,
            facing: CAM_FACING_FRONT,
            sensor_orientation: 270,
            min_width: 320,
            min_height: 240,
            max_width: 1280,
            max_height: 720,
            supports_hw_zero_copy: true,
            name: "ASL Front Camera".into(),
            sizes: vec![NativeCameraSize {
                width: 640,
                height: 480,
                max_fps: 30,
            }],
        },
    ]
}

pub(super) async fn connect_camera_proxy(path: &Path) -> (zbus::Connection, CameraProxy<'static>) {
    let stream = UnixStream::connect(path).expect("connect unix");
    let conn = zbus::connection::Builder::unix_stream(stream)
        .p2p()
        .build()
        .await
        .expect("p2p dbus handshake");
    let proxy = CameraProxy::new(&conn).await.expect("camera proxy");
    (conn, proxy)
}

pub(super) async fn next_item<S: Stream + Unpin>(stream: &mut S) -> Option<S::Item> {
    tokio::time::timeout(
        Duration::from_secs(2),
        poll_fn(|cx| Pin::new(&mut *stream).poll_next(cx)),
    )
    .await
    .expect("timed out waiting for D-Bus signal")
}

fn make_sealed_slot_fd(size: u64) -> OwnedFd {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, ftruncate, memfd_create};
        let fd = memfd_create(
            "asl-cam-test-slot",
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
        )
        .expect("memfd_create");
        ftruncate(&fd, size).expect("ftruncate");
        fcntl_add_seals(&fd, SealFlags::SHRINK | SealFlags::GROW).expect("seals");
        fd
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        static FILE_SEQ: AtomicU64 = AtomicU64::new(0);
        let id = FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("asl-cam-slot-{}-{id}.tmp", std::process::id()));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("create slot file");
        let _ = std::fs::remove_file(&path);
        file.set_len(size).expect("set_len");
        file.into()
    }
}

async fn register_and_queue_cpu_slot(
    proxy: &CameraProxy<'_>,
    slot_index: u32,
) -> (OwnedFd, RawMmap) {
    let fd = make_sealed_slot_fd(4096);
    // SAFETY: Test exclusively reads this mapping after receiving `FrameReady`.
    let map = unsafe { RawMmap::map_sealed_memfd(fd.as_fd(), 4096, ProtFlags::READ) }.expect("map");
    let dup = fd.try_clone().expect("dup slot fd");
    proxy
        .register_slot(slot_index, 4096, ZbusOwnedFd::from(dup))
        .await
        .expect("register_slot");
    proxy.queue_slot(slot_index).await.expect("queue_slot");
    (fd, map)
}

#[tokio::test]
async fn list_cameras_and_permission_denied_never_leak_active_streams() {
    let sock_path = temp_socket_path("list-eacces");
    let host = MockCameraHost::failing(CameraError::PermissionDenied {
        reason: "denied".to_owned(),
    });
    let server = CameraServer::start(
        sock_path.clone(),
        sample_devices(),
        Arc::clone(&host) as Arc<dyn CameraHost>,
        Arc::new(MockTransport),
        Arc::new(MockHwFactory::default()),
    )
    .expect("start server");

    // 1. ListCameras replies from cached metadata without touching Kotlin.
    let (_conn, proxy) = connect_camera_proxy(&sock_path).await;
    let devices = proxy.list_cameras().await.expect("list_cameras");
    assert_eq!(devices.len(), 2);
    assert_eq!(
        (devices[0].0, devices[0].1, devices[0].9.len()),
        (0, CAM_FACING_BACK, 2)
    );
    assert_eq!(
        devices[0].7 & CAM_CAP_FLAG_HW_ZERO_COPY,
        CAM_CAP_FLAG_HW_ZERO_COPY
    );
    assert_eq!((devices[1].0, devices[1].1), (1, CAM_FACING_FRONT));
    assert!(lock_unpoison(&host.calls).is_empty());

    // 2. Permission denied (EACCES) rolls back cleanly and keeps stream count at 0.
    let err = proxy
        .start_stream(0, CAM_STREAM_MODE_CPU_MEMFD, CAM_PIXFMT_NV12, 16, 16, 30, 2)
        .await
        .expect_err("expected permission denied");
    assert_eq!(err.errno(), Errno::EACCES);
    assert_eq!(server.active_stream_count(), 0);
    assert!(lock_unpoison(&host.transitions).is_empty());

    drop(proxy);
    server.shutdown().await;
}

#[tokio::test]
async fn multi_client_cpu_fanout_libyuv_conversion_and_async_error() {
    let sock_path = temp_socket_path("cpu-fanout");
    let host = MockCameraHost::ok(Some(0));
    let server = Arc::new(
        CameraServer::start(
            sock_path.clone(),
            sample_devices(),
            Arc::clone(&host) as Arc<dyn CameraHost>,
            Arc::new(MockTransport),
            Arc::new(MockHwFactory::default()),
        )
        .expect("start server"),
    );

    let (conn1, p1) = connect_camera_proxy(&sock_path).await;
    let (conn2, p2) = connect_camera_proxy(&sock_path).await;
    let (conn3, p3) = connect_camera_proxy(&sock_path).await;

    let mut fr1 = p1.receive_frame_ready().await.expect("fr1");
    let mut fr2 = p2.receive_frame_ready().await.expect("fr2");
    let mut fr3 = p3.receive_frame_ready().await.expect("fr3");
    let mut er1 = p1.receive_stream_error().await.expect("er1");
    let mut er2 = p2.receive_stream_error().await.expect("er2");
    let mut er3 = p3.receive_stream_error().await.expect("er3");

    p1.start_stream(0, CAM_STREAM_MODE_CPU_MEMFD, CAM_PIXFMT_NV12, 8, 8, 30, 2)
        .await
        .expect("p1 start");
    p2.start_stream(0, CAM_STREAM_MODE_CPU_MEMFD, CAM_PIXFMT_YUYV, 8, 8, 30, 2)
        .await
        .expect("p2 start");
    p3.start_stream(0, CAM_STREAM_MODE_CPU_MEMFD, CAM_PIXFMT_YU12, 8, 8, 30, 2)
        .await
        .expect("p3 start");
    assert_eq!(lock_unpoison(&host.calls).len(), 1);
    assert_eq!(*lock_unpoison(&host.transitions), vec![1]);

    let (_fd1, map1) = register_and_queue_cpu_slot(&p1, 0).await;
    let (_fd2, map2) = register_and_queue_cpu_slot(&p2, 0).await;
    let (_fd3, map3) = register_and_queue_cpu_slot(&p3, 0).await;

    let y_buf = vec![0x60u8; 64];
    let u_buf = vec![0x80u8; 16];
    let v_buf = vec![0x90u8; 16];
    let meta = NativeCpuFrameMeta {
        camera_index: 0,
        stride_y: 8,
        stride_u: 4,
        stride_v: 4,
        uv_pixel_stride: 1,
        src_width: 8,
        src_height: 8,
        rotation_deg: 90,
        mirror_h: true,
        timestamp_ns: 123_456_789,
    };
    server.on_cpu_frame(meta, &y_buf, &u_buf, &v_buf);

    let s1 = next_item(&mut fr1).await.unwrap();
    let ev1 = s1.args().unwrap();
    assert_eq!((ev1.bytes_used, ev1.stride_y, ev1.uv_offset), (96, 8, 64));
    assert!(map1.as_slice()[..64].iter().all(|&b| b == 0x60));
    assert_eq!(&map1.as_slice()[64..66], &[0x80, 0x90]);

    let s2 = next_item(&mut fr2).await.unwrap();
    let ev2 = s2.args().unwrap();
    assert_eq!((ev2.bytes_used, ev2.stride_y), (128, 16));
    assert_eq!(&map2.as_slice()[0..4], &[0x60, 0x80, 0x60, 0x90]);

    let s3 = next_item(&mut fr3).await.unwrap();
    let ev3 = s3.args().unwrap();
    assert_eq!((ev3.bytes_used, ev3.stride_uv), (96, 4));
    assert!(map3.as_slice()[64..80].iter().all(|&b| b == 0x80));
    assert!(map3.as_slice()[80..96].iter().all(|&b| b == 0x90));

    server.report_stream_error(
        u32::MAX,
        0,
        CameraError::PermissionDenied {
            reason: "revoked".to_owned(),
        },
    );
    for stream in [&mut er1, &mut er2, &mut er3] {
        let sig = next_item(stream).await.unwrap();
        let ev = sig.args().unwrap();
        assert_eq!(ev.error_name, "dev.asl.Error.EACCES");
    }

    p1.stop_stream().await.expect("p1 stop");
    assert_eq!(lock_unpoison(&host.calls).len(), 1);

    drop((fr2, er2, p2, conn2));
    drop((fr3, er3, p3, conn3));
    for _ in 0..50 {
        if server.active_stream_count() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(*lock_unpoison(&host.transitions), vec![1, 0]);
    assert_eq!(
        lock_unpoison(&host.calls).last(),
        Some(&RecordedHostCall::Stop {
            camera_index: 0,
            mode: CAM_STREAM_MODE_CPU_MEMFD,
        })
    );
    drop((fr1, er1, p1, conn1));
    server.shutdown().await;
}
