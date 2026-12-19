//! Host unit tests verifying `CameraServer` wire codecs, cached device enumeration, `-EACCES`
//! permission error propagation, multi-client CPU fanout with zero-alloc `libyuv` conversion,
//! and async `CAM_EVT_ERROR` delivery.

mod hw_tests;

use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use asl_abi_camera::{
    CAM_CAP_FLAG_HW_ZERO_COPY, CAM_CMD_LIST_CAMERAS, CAM_CMD_QUEUE_SLOT, CAM_CMD_REGISTER_SLOT,
    CAM_CMD_START_STREAM, CAM_CMD_STOP_STREAM, CAM_EVT_ERROR, CAM_EVT_FRAME_READY, CAM_FACING_BACK,
    CAM_FACING_FRONT, CAM_PIXFMT_NV12, CAM_PIXFMT_YU12, CAM_PIXFMT_YUYV, CAM_RESP_CAMERAS,
    CAM_STREAM_MODE_CPU_MEMFD, CamDeviceInfoWire, CamEvtError, CamEvtFrameReady, CamMsgHeader,
    CamRegisterSlotReq, CamRespListHeader, CamRespOk, CamSlotReq, CamStartStreamReq,
};
use asl_media::ahb_pool::{AhbBufferMeta, AhbPoolSender, AhbTransport, alloc_pool_id};
use asl_media::mmap::RawMmap;
use asl_media::seqpacket::{connect_seqpacket, recv_seqpacket_timeout, send_seqpacket_with_fds};
use asl_media::sync::lock_unpoison;
use rustix::mm::ProtFlags;
use zerocopy::{FromBytes, IntoBytes};

use crate::bridge::{CameraCommandBridge, NativeCameraCommand};
use crate::hw_pool::{HW_POOL_SLOTS, UprightPool};
use crate::protocol::{LINUX_EACCES, NativeCameraDeviceInfo, NativeCameraSize, NativeCpuFrameMeta};
use crate::server::{
    ActiveStreamsCallback, CameraServer, HwFrameSink, HwStartParams, HwStreamFactory,
    HwStreamHandle,
};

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

pub(super) async fn rpc_call(
    sock: BorrowedFd<'_>,
    payload: &[u8],
    fds: &[BorrowedFd<'_>],
) -> (Vec<u8>, Vec<OwnedFd>) {
    let sock = sock.try_clone_to_owned().expect("dup sock");
    let payload = payload.to_vec();
    let owned_fds: Vec<OwnedFd> = fds
        .iter()
        .map(|f| f.try_clone_to_owned().expect("dup fd"))
        .collect();
    tokio::task::spawn_blocking(move || {
        let borrowed: Vec<BorrowedFd<'_>> = owned_fds.iter().map(OwnedFd::as_fd).collect();
        send_seqpacket_with_fds(sock.as_fd(), &payload, &borrowed).expect("send rpc");
        let mut buf = vec![0u8; 8192];
        let (n, rx_fds) = recv_seqpacket_timeout(sock.as_fd(), &mut buf, 4, Duration::from_secs(2))
            .expect("recv rpc");
        buf.truncate(n);
        (buf, rx_fds)
    })
    .await
    .expect("rpc task")
}

pub(super) async fn recv_event(sock: BorrowedFd<'_>) -> (Vec<u8>, Vec<OwnedFd>) {
    let sock = sock.try_clone_to_owned().expect("dup sock");
    tokio::task::spawn_blocking(move || {
        let mut buf = vec![0u8; 4096];
        let (n, rx_fds) = recv_seqpacket_timeout(sock.as_fd(), &mut buf, 4, Duration::from_secs(2))
            .expect("recv evt");
        buf.truncate(n);
        (buf, rx_fds)
    })
    .await
    .expect("evt task")
}

pub(super) async fn start_stream_rpc(
    sock: BorrowedFd<'_>,
    seq: u32,
    mode: u32,
    pixfmt: u32,
    width: u32,
    height: u32,
) -> i32 {
    let req = CamStartStreamReq {
        opcode: CAM_CMD_START_STREAM,
        seq,
        camera_index: 0,
        mode,
        pixfmt,
        width,
        height,
        fps: 30,
        num_slots: 2,
        reserved: 0,
    };
    let (resp, _) = rpc_call(sock, req.as_bytes(), &[]).await;
    CamRespOk::read_from_prefix(&resp)
        .expect("resp ok")
        .0
        .status
}

pub(super) fn queue_slot_cmd(sock: BorrowedFd<'_>, slot_index: u32) {
    let req = CamSlotReq {
        opcode: CAM_CMD_QUEUE_SLOT,
        seq: 0,
        slot_index,
    };
    send_seqpacket_with_fds(sock, req.as_bytes(), &[]).expect("queue slot");
}

async fn register_and_queue_cpu_slot(sock: BorrowedFd<'_>, slot_index: u32) -> (OwnedFd, RawMmap) {
    let fd = make_sealed_slot_fd(4096);
    // SAFETY: Test exclusively reads this mapping after receiving `CAM_EVT_FRAME_READY`.
    let map = unsafe { RawMmap::map_sealed_memfd(fd.as_fd(), 4096, ProtFlags::READ) }.expect("map");
    let reg = CamRegisterSlotReq {
        opcode: CAM_CMD_REGISTER_SLOT,
        seq: 2,
        slot_index,
        size: 4096,
    };
    let (resp, _) = rpc_call(sock, reg.as_bytes(), &[fd.as_fd()]).await;
    assert_eq!(CamRespOk::read_from_prefix(&resp).unwrap().0.status, 0);
    queue_slot_cmd(sock, slot_index);
    (fd, map)
}

pub(super) fn spawn_auto_ok_host(
    bridge: Arc<CameraCommandBridge>,
    expected_window: Option<u64>,
) -> (
    Arc<Mutex<Vec<NativeCameraCommand>>>,
    tokio::task::JoinHandle<()>,
) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_bg = Arc::clone(&seen);
    let handle = tokio::spawn(async move {
        while let Some(cmd) = bridge.next().await {
            let req_id = match &cmd {
                NativeCameraCommand::StartStream {
                    request_id,
                    surface_window,
                    ..
                } => {
                    if let Some(exp) = expected_window {
                        assert_eq!(*surface_window, exp);
                    }
                    *request_id
                }
                NativeCameraCommand::StopStream { request_id, .. } => *request_id,
            };
            lock_unpoison(&seen_bg).push(cmd);
            bridge.complete(req_id, 0);
        }
    });
    (seen, handle)
}

#[tokio::test]
async fn list_cameras_and_permission_denied_never_leak_active_streams() {
    let sock_path = temp_socket_path("list-eacces");
    let bridge = Arc::new(CameraCommandBridge::new());
    let idle_events = Arc::new(Mutex::new(Vec::<u32>::new()));
    let idle_cb_log = Arc::clone(&idle_events);
    let on_active: ActiveStreamsCallback =
        Arc::new(move |count| lock_unpoison(&idle_cb_log).push(count));
    let server = CameraServer::start(
        sock_path.clone(),
        sample_devices(),
        Arc::clone(&bridge),
        Arc::new(MockTransport),
        Arc::new(MockHwFactory::default()),
        on_active,
    )
    .expect("start server");

    // 1. CAM_CMD_LIST_CAMERAS replies from cached metadata without touching Kotlin.
    let client = connect_seqpacket(&sock_path).expect("connect");
    let list_req = CamMsgHeader {
        opcode: CAM_CMD_LIST_CAMERAS,
        seq: 1,
    };
    let (resp, fds) = rpc_call(client.as_fd(), list_req.as_bytes(), &[]).await;
    assert!(fds.is_empty());
    let (hdr, rest) = CamRespListHeader::read_from_prefix(&resp).expect("list header");
    assert_eq!((hdr.opcode, hdr.seq, hdr.count), (CAM_RESP_CAMERAS, 1, 2));
    let (dev0, rest) = CamDeviceInfoWire::read_from_prefix(rest).expect("dev0");
    let (dev1, _) = CamDeviceInfoWire::read_from_prefix(rest).expect("dev1");
    assert_eq!(
        (dev0.camera_index, dev0.facing, dev0.num_sizes),
        (0, CAM_FACING_BACK, 2)
    );
    assert_eq!(
        dev0.flags & CAM_CAP_FLAG_HW_ZERO_COPY,
        CAM_CAP_FLAG_HW_ZERO_COPY
    );
    assert_eq!((dev1.camera_index, dev1.facing), (1, CAM_FACING_FRONT));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), bridge.next())
            .await
            .is_err()
    );

    // 2. Permission denied (-EACCES) from Kotlin rolls back cleanly and keeps stream count at 0.
    let bridge_host = Arc::clone(&bridge);
    let host_task = tokio::spawn(async move {
        let NativeCameraCommand::StartStream {
            request_id,
            surface_window,
            ..
        } = bridge_host.next().await.expect("StartStream")
        else {
            panic!("expected StartStream");
        };
        assert_eq!(surface_window, 0);
        bridge_host.complete(request_id, -LINUX_EACCES);
    });
    let status = start_stream_rpc(
        client.as_fd(),
        2,
        CAM_STREAM_MODE_CPU_MEMFD,
        CAM_PIXFMT_NV12,
        16,
        16,
    )
    .await;
    assert_eq!(status, -LINUX_EACCES);
    host_task.await.expect("host task");
    assert_eq!(server.active_stream_count(), 0);
    assert!(lock_unpoison(&idle_events).is_empty());

    drop(client);
    server.shutdown().await;
}

#[tokio::test]
async fn multi_client_cpu_fanout_libyuv_conversion_and_async_error() {
    let sock_path = temp_socket_path("cpu-fanout");
    let bridge = Arc::new(CameraCommandBridge::new());
    let transitions = Arc::new(Mutex::new(Vec::<u32>::new()));
    let trans_cb = Arc::clone(&transitions);
    let server = Arc::new(
        CameraServer::start(
            sock_path.clone(),
            sample_devices(),
            Arc::clone(&bridge),
            Arc::new(MockTransport),
            Arc::new(MockHwFactory::default()),
            Arc::new(move |n| lock_unpoison(&trans_cb).push(n)),
        )
        .expect("start server"),
    );
    let (commands_seen, host_task) = spawn_auto_ok_host(Arc::clone(&bridge), Some(0));

    let c1 = connect_seqpacket(&sock_path).expect("c1");
    let c2 = connect_seqpacket(&sock_path).expect("c2");
    let c3 = connect_seqpacket(&sock_path).expect("c3");
    assert_eq!(
        start_stream_rpc(
            c1.as_fd(),
            1,
            CAM_STREAM_MODE_CPU_MEMFD,
            CAM_PIXFMT_NV12,
            8,
            8
        )
        .await,
        0
    );
    assert_eq!(
        start_stream_rpc(
            c2.as_fd(),
            1,
            CAM_STREAM_MODE_CPU_MEMFD,
            CAM_PIXFMT_YUYV,
            8,
            8
        )
        .await,
        0
    );
    assert_eq!(
        start_stream_rpc(
            c3.as_fd(),
            1,
            CAM_STREAM_MODE_CPU_MEMFD,
            CAM_PIXFMT_YU12,
            8,
            8
        )
        .await,
        0
    );
    assert_eq!(lock_unpoison(&commands_seen).len(), 1);
    assert_eq!(*lock_unpoison(&transitions), vec![1]);

    let (_fd1, map1) = register_and_queue_cpu_slot(c1.as_fd(), 0).await;
    let (_fd2, map2) = register_and_queue_cpu_slot(c2.as_fd(), 0).await;
    let (_fd3, map3) = register_and_queue_cpu_slot(c3.as_fd(), 0).await;
    tokio::time::sleep(Duration::from_millis(20)).await;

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

    verify_cpu_outputs(&c1, &c2, &c3, &map1, &map2, &map3, &server).await;
    verify_cpu_fanout_teardown(c1, c2, c3, &server, &commands_seen, &transitions).await;

    server.shutdown().await;
    host_task.await.expect("host task");
}

async fn verify_cpu_outputs(
    c1: &OwnedFd,
    c2: &OwnedFd,
    c3: &OwnedFd,
    map1: &RawMmap,
    map2: &RawMmap,
    map3: &RawMmap,
    server: &CameraServer<MockTransport>,
) {
    let (ev1, _) =
        CamEvtFrameReady::read_from_prefix(&recv_event(c1.as_fd()).await.0).expect("ev1");
    assert_eq!(
        (ev1.opcode, ev1.bytes_used, ev1.stride_y, ev1.uv_offset),
        (CAM_EVT_FRAME_READY, 96, 8, 64)
    );
    assert!(map1.as_slice()[..64].iter().all(|&b| b == 0x60));
    assert_eq!(&map1.as_slice()[64..66], &[0x80, 0x90]);

    let (ev2, _) =
        CamEvtFrameReady::read_from_prefix(&recv_event(c2.as_fd()).await.0).expect("ev2");
    assert_eq!((ev2.bytes_used, ev2.stride_y), (128, 16));
    assert_eq!(&map2.as_slice()[0..4], &[0x60, 0x80, 0x60, 0x90]);

    let (ev3, _) =
        CamEvtFrameReady::read_from_prefix(&recv_event(c3.as_fd()).await.0).expect("ev3");
    assert_eq!((ev3.bytes_used, ev3.stride_uv), (96, 4));
    assert!(map3.as_slice()[64..80].iter().all(|&b| b == 0x80));
    assert!(map3.as_slice()[80..96].iter().all(|&b| b == 0x90));

    server.report_stream_error(u32::MAX, 0, -LINUX_EACCES);
    for conn in [c1, c2, c3] {
        let (err_evt, _) =
            CamEvtError::read_from_prefix(&recv_event(conn.as_fd()).await.0).expect("err");
        assert_eq!(
            (err_evt.opcode, err_evt.errno),
            (CAM_EVT_ERROR, -LINUX_EACCES)
        );
    }
}

async fn verify_cpu_fanout_teardown(
    c1: OwnedFd,
    c2: OwnedFd,
    c3: OwnedFd,
    server: &CameraServer<MockTransport>,
    commands_seen: &Mutex<Vec<NativeCameraCommand>>,
    transitions: &Mutex<Vec<u32>>,
) {
    let stop_req = CamMsgHeader {
        opcode: CAM_CMD_STOP_STREAM,
        seq: 3,
    };
    let (s1, _) = rpc_call(c1.as_fd(), stop_req.as_bytes(), &[]).await;
    assert_eq!(CamRespOk::read_from_prefix(&s1).unwrap().0.status, 0);
    assert_eq!(lock_unpoison(commands_seen).len(), 1);

    drop(c2);
    drop(c3);
    for _ in 0..50 {
        if server.active_stream_count() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(*lock_unpoison(transitions), vec![1, 0]);
    assert!(matches!(
        lock_unpoison(commands_seen).last(),
        Some(NativeCameraCommand::StopStream {
            camera_index: 0,
            mode: CAM_STREAM_MODE_CPU_MEMFD,
            ..
        })
    ));
    drop(c1);
}
