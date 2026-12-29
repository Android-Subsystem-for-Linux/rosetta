//! Host tests for `KmsServer` orientation mode-match gating and detached pacing.

use std::collections::HashMap;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use asl_media::seqpacket::connect_seqpacket as connect_client;
use zerocopy::{FromBytes, IntoBytes};

use crate::bridge::{AslComposeLayer, FrameResult, GraphicsBackend, ShmFdSource, ShmUploadError};
use crate::pixel::{DRM_FORMAT_ABGR8888, DmabufFormatSet, PixelRect};

use super::protocol::*;
use super::server::{KmsDisplayConfig, KmsEvents, KmsServer};
use super::tests::{
    MockBackend, RecordedEvents, TestDir, make_add_fb, make_single_plane_commit,
    recv_packet_blocking, send_rpc_and_recv,
};

#[tokio::test]
async fn kms_server_suppresses_stale_orientation_frames_until_hotplug_modeset() {
    let dir = TestDir::new("kms-orient");
    let kms_sock = dir.0.join("kms");
    let events = Arc::new(RecordedEvents::default());
    let (senders, receivers) = KmsServer::prepare_channels();
    let backend = Arc::new(MockBackend {
        next_2d: AtomicU32::new(0x8000_0001),
        open_cbs: Mutex::new(HashMap::new()),
        uploaded_2d: Mutex::new(Vec::new()),
        submitted_scenes: Mutex::new(Vec::new()),
        submitted_kms_sizes: Mutex::new(Vec::new()),
        on_frame_result: senders.frame_result_sender(),
        on_vblank: senders.vblank_notifier(),
    });
    let server = KmsServer::start(
        kms_sock.clone(),
        Arc::clone(&backend) as Arc<dyn GraphicsBackend>,
        Arc::clone(&events) as Arc<dyn KmsEvents>,
        KmsDisplayConfig {
            width: 1080,
            height: 2400,
            refresh_mhz: 120_000,
            scale: 2.0,
            phys_width_mm: 70,
            phys_height_mm: 155,
        },
        &DmabufFormatSet::default(),
        receivers,
        &tokio::runtime::Handle::current(),
    )
    .expect("start KmsServer");

    server.set_attached(true);
    tokio::time::sleep(Duration::from_millis(20)).await;

    let sock_path = kms_sock.clone();
    let sock = tokio::task::spawn_blocking(move || {
        let sock = connect_client(&sock_path).expect("connect kms");
        let add_port = make_add_fb(
            10,
            KMS_BUF_KIND_VIRTGPU_RES,
            0x100,
            1080,
            2400,
            DRM_FORMAT_ABGR8888,
            0,
        );
        assert_eq!(
            send_rpc_and_recv(&sock, KMS_OP_ADD_FB, 1, add_port.as_bytes(), &[])
                .0
                .flags,
            0
        );

        let add_land = make_add_fb(
            20,
            KMS_BUF_KIND_VIRTGPU_RES,
            0x200,
            2400,
            1080,
            DRM_FORMAT_ABGR8888,
            0,
        );
        assert_eq!(
            send_rpc_and_recv(&sock, KMS_OP_ADD_FB, 2, add_land.as_bytes(), &[])
                .0
                .flags,
            0
        );

        let commit = make_single_plane_commit(1, 10, 1080, 2400);
        assert_eq!(
            send_rpc_and_recv(&sock, KMS_OP_ATOMIC_COMMIT, 3, &commit, &[])
                .0
                .flags,
            0
        );
        let mut ev_buf = vec![0u8; 4096];
        let (n, _) = recv_packet_blocking(sock.as_fd(), &mut ev_buf).expect("flip 1");
        assert_eq!(
            decode_header(&ev_buf[..n]).unwrap().0.op,
            KMS_EVENT_FLIP_COMPLETE
        );
        sock
    })
    .await
    .unwrap();
    assert!(events.surface_presented.load(Ordering::Acquire));
    assert_eq!(backend.submitted_scenes.lock().unwrap().len(), 1);

    // Rotate to landscape: stale portrait buffer must NOT be resubmitted or mark presented.
    server.update_configure(
        KmsDisplayConfig {
            width: 2400,
            height: 1080,
            refresh_mhz: 120_000,
            scale: 2.0,
            phys_width_mm: 155,
            phys_height_mm: 70,
        },
        true,
    );
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!events.surface_presented.load(Ordering::Acquire));
    assert_eq!(backend.submitted_scenes.lock().unwrap().len(), 1);

    let sock = tokio::task::spawn_blocking(move || {
        let mut ev_buf = vec![0u8; 4096];
        let (n, _) = recv_packet_blocking(sock.as_fd(), &mut ev_buf).expect("display changed");
        assert_eq!(
            decode_header(&ev_buf[..n]).unwrap().0.op,
            KMS_EVENT_DISPLAY_CHANGED
        );

        let stale = make_single_plane_commit(2, 10, 1080, 2400);
        assert_eq!(
            send_rpc_and_recv(&sock, KMS_OP_ATOMIC_COMMIT, 4, &stale, &[])
                .0
                .flags,
            0
        );
        let (n, _) = recv_packet_blocking(sock.as_fd(), &mut ev_buf).expect("paced flip 2");
        assert_eq!(
            decode_header(&ev_buf[..n]).unwrap().0.op,
            KMS_EVENT_FLIP_COMPLETE
        );
        sock
    })
    .await
    .unwrap();
    assert!(!events.surface_presented.load(Ordering::Acquire));
    assert_eq!(backend.submitted_scenes.lock().unwrap().len(), 1);

    let _sock = tokio::task::spawn_blocking(move || {
        let land = make_single_plane_commit(3, 20, 2400, 1080);
        assert_eq!(
            send_rpc_and_recv(&sock, KMS_OP_ATOMIC_COMMIT, 5, &land, &[])
                .0
                .flags,
            0
        );
        let mut ev_buf = vec![0u8; 4096];
        let (n, _) = recv_packet_blocking(sock.as_fd(), &mut ev_buf).expect("flip 3");
        assert_eq!(
            decode_header(&ev_buf[..n]).unwrap().0.op,
            KMS_EVENT_FLIP_COMPLETE
        );
        sock
    })
    .await
    .unwrap();
    assert!(events.surface_presented.load(Ordering::Acquire));
    assert_eq!(backend.submitted_scenes.lock().unwrap().len(), 2);
    server.shutdown().await;
}

#[tokio::test]
async fn kms_server_detached_paces_at_low_rate_and_wakes_immediately_on_attach() {
    let dir = TestDir::new("kms-detached-pace");
    let kms_sock = dir.0.join("kms");
    let events = Arc::new(RecordedEvents::default());
    let (senders, receivers) = KmsServer::prepare_channels();
    let backend = Arc::new(MockBackend {
        next_2d: AtomicU32::new(0x8000_0001),
        open_cbs: Mutex::new(HashMap::new()),
        uploaded_2d: Mutex::new(Vec::new()),
        submitted_scenes: Mutex::new(Vec::new()),
        submitted_kms_sizes: Mutex::new(Vec::new()),
        on_frame_result: senders.frame_result_sender(),
        on_vblank: senders.vblank_notifier(),
    });
    let server = KmsServer::start(
        kms_sock.clone(),
        Arc::clone(&backend) as Arc<dyn GraphicsBackend>,
        Arc::clone(&events) as Arc<dyn KmsEvents>,
        KmsDisplayConfig {
            width: 1080,
            height: 2400,
            refresh_mhz: 120_000,
            scale: 2.0,
            phys_width_mm: 70,
            phys_height_mm: 155,
        },
        &DmabufFormatSet::default(),
        receivers,
        &tokio::runtime::Handle::current(),
    )
    .expect("start KmsServer");

    tokio::time::sleep(Duration::from_millis(20)).await;
    let sock_path = kms_sock.clone();
    let sock = tokio::task::spawn_blocking(move || {
        let sock = connect_client(&sock_path).expect("connect kms");
        let add = make_add_fb(
            10,
            KMS_BUF_KIND_VIRTGPU_RES,
            0x300,
            1080,
            2400,
            DRM_FORMAT_ABGR8888,
            0,
        );
        assert_eq!(
            send_rpc_and_recv(&sock, KMS_OP_ADD_FB, 1, add.as_bytes(), &[])
                .0
                .flags,
            0
        );

        let commit = make_single_plane_commit(1, 10, 1080, 2400);
        let t0 = std::time::Instant::now();
        assert_eq!(
            send_rpc_and_recv(&sock, KMS_OP_ATOMIC_COMMIT, 2, &commit, &[])
                .0
                .flags,
            0
        );
        let mut ev_buf = vec![0u8; 4096];
        let (n, _) = recv_packet_blocking(sock.as_fd(), &mut ev_buf).expect("detached flip 1");
        let dt = t0.elapsed();
        assert_eq!(
            decode_header(&ev_buf[..n]).unwrap().0.op,
            KMS_EVENT_FLIP_COMPLETE
        );
        assert!(
            dt >= Duration::from_millis(180),
            "detached flip fired too fast ({dt:?}); expected ~250ms pacing"
        );

        let commit2 = make_single_plane_commit(2, 10, 1080, 2400);
        assert_eq!(
            send_rpc_and_recv(&sock, KMS_OP_ATOMIC_COMMIT, 3, &commit2, &[])
                .0
                .flags,
            0
        );
        sock
    })
    .await
    .unwrap();

    tokio::time::sleep(Duration::from_millis(30)).await;
    let t_attach = std::time::Instant::now();
    server.set_attached(true);

    let wake_dt = tokio::task::spawn_blocking(move || {
        let mut ev_buf = vec![0u8; 4096];
        let mut got_flip = false;
        while !got_flip {
            let (n, _) = recv_packet_blocking(sock.as_fd(), &mut ev_buf).expect("post-attach ev");
            if decode_header(&ev_buf[..n]).unwrap().0.op == KMS_EVENT_FLIP_COMPLETE {
                got_flip = true;
            }
        }
        t_attach.elapsed()
    })
    .await
    .unwrap();
    assert!(
        wake_dt < Duration::from_millis(120),
        "re-attach did not wake detached paced flip promptly ({wake_dt:?})"
    );
    server.shutdown().await;
}

#[tokio::test]
async fn kms_server_pipelined_commit_pins_displaced_buffer_until_presented() {
    let dir = TestDir::new("kms-commit");
    let kms_sock = dir.0.join("kms");
    let events = Arc::new(RecordedEvents::default());
    let (senders, receivers) = KmsServer::prepare_channels();
    let frame_tx = senders.frame_result_sender();

    struct DeferredBackend {
        open_cbs: Mutex<HashMap<u32, usize>>,
        seqs: Mutex<Vec<u64>>,
    }
    impl GraphicsBackend for DeferredBackend {
        fn create_2d_buffer(&self, _: i32, _: i32, _: u32) -> Option<u32> {
            None
        }
        fn upload_2d_buffer(
            &self,
            _: u32,
            _: PixelRect,
            _: ShmFdSource<'_>,
        ) -> Result<(), ShmUploadError> {
            Ok(())
        }
        fn open_color_buffer(&self, cb_handle: u32) -> bool {
            *self.open_cbs.lock().unwrap().entry(cb_handle).or_insert(0) += 1;
            true
        }
        fn close_color_buffer(&self, cb_handle: u32) {
            let mut map = self.open_cbs.lock().unwrap();
            if let Some(rc) = map.get_mut(&cb_handle) {
                *rc = rc.saturating_sub(1);
                if *rc == 0 {
                    map.remove(&cb_handle);
                }
            }
        }
        fn submit_scene(&self, seq: u64, _: u32, _: u32, _: Vec<AslComposeLayer>) {
            self.seqs.lock().unwrap().push(seq);
        }
        fn request_vblank(&self) {}
    }

    let backend = Arc::new(DeferredBackend {
        open_cbs: Mutex::new(HashMap::new()),
        seqs: Mutex::new(Vec::new()),
    });
    let server = KmsServer::start(
        kms_sock.clone(),
        Arc::clone(&backend) as Arc<dyn GraphicsBackend>,
        Arc::clone(&events) as Arc<dyn KmsEvents>,
        KmsDisplayConfig::default(),
        &DmabufFormatSet::default(),
        receivers,
        &tokio::runtime::Handle::current(),
    )
    .expect("start KmsServer");
    server.set_attached(true);
    tokio::time::sleep(Duration::from_millis(20)).await;

    let sock = tokio::task::spawn_blocking(move || connect_client(&kms_sock).expect("connect"))
        .await
        .unwrap();

    let add_ext = |sock: &OwnedFd, req_id: u32, fb_id: u32, handle: u32| {
        let body = make_add_fb(
            fb_id,
            KMS_BUF_KIND_VIRTGPU_RES,
            handle,
            1080,
            1920,
            DRM_FORMAT_ABGR8888,
            0,
        );
        let (hdr, _) = send_rpc_and_recv(sock, KMS_OP_ADD_FB, req_id, body.as_bytes(), &[]);
        assert_eq!(hdr.flags, 0);
    };
    let make_commit =
        |commit_id: u64, fb_id: u32| make_single_plane_commit(commit_id, fb_id, 1080, 1920);

    let sock = tokio::task::spawn_blocking(move || {
        add_ext(&sock, 1, 10, 0x1001);
        add_ext(&sock, 2, 11, 0x1002);
        let (hdr, _) = send_rpc_and_recv(&sock, KMS_OP_ATOMIC_COMMIT, 3, &make_commit(1, 10), &[]);
        assert_eq!(hdr.flags, 0);
        sock
    })
    .await
    .unwrap();

    tokio::time::sleep(Duration::from_millis(20)).await;
    let seq1 = backend.seqs.lock().unwrap()[0];
    frame_tx(FrameResult::Committed {
        seq: seq1,
        vsync_time_ns: 1000,
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(events.surface_presented.load(Ordering::Acquire));

    let sock = tokio::task::spawn_blocking(move || {
        let mut ev = vec![0u8; 4096];
        let (n, _) = recv_packet_blocking(sock.as_fd(), &mut ev).expect("flip 1");
        let (h, b) = decode_header(&ev[..n]).unwrap();
        assert_eq!(h.op, KMS_EVENT_FLIP_COMPLETE);
        let (flip, _) = KmsFlipCompleteEvent::read_from_prefix(b).unwrap();
        assert_eq!(flip.commit_id, 1);

        let (hdr, _) = send_rpc_and_recv(&sock, KMS_OP_ATOMIC_COMMIT, 4, &make_commit(2, 11), &[]);
        assert_eq!(hdr.flags, 0);
        let (hdr, _) = send_rpc_and_recv(&sock, KMS_OP_RM_FB, 5, &10u32.to_le_bytes(), &[]);
        assert_eq!(hdr.flags, 0);
        sock
    })
    .await
    .unwrap();

    tokio::time::sleep(Duration::from_millis(20)).await;
    let seq2 = backend.seqs.lock().unwrap()[1];
    frame_tx(FrameResult::Committed {
        seq: seq2,
        vsync_time_ns: 2000,
    });
    tokio::time::sleep(Duration::from_millis(20)).await;

    let sock = tokio::task::spawn_blocking(move || {
        let mut ev = vec![0u8; 4096];
        let (n, _) = recv_packet_blocking(sock.as_fd(), &mut ev).expect("flip 2");
        let (h, b) = decode_header(&ev[..n]).unwrap();
        assert_eq!(h.op, KMS_EVENT_FLIP_COMPLETE);
        let (flip, _) = KmsFlipCompleteEvent::read_from_prefix(b).unwrap();
        assert_eq!(flip.commit_id, 2);
        sock
    })
    .await
    .unwrap();
    assert!(backend.open_cbs.lock().unwrap().contains_key(&0x1001));

    frame_tx(FrameResult::Presented {
        seq: seq2,
        vsync_time_ns: 2500,
        present_fence: None,
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!backend.open_cbs.lock().unwrap().contains_key(&0x1001));
    assert!(backend.open_cbs.lock().unwrap().contains_key(&0x1002));
    drop(sock);
    server.shutdown().await;
}

#[tokio::test]
async fn kms_server_hot_configure_display_preserves_attach_and_stamps_scene_size() {
    let dir = TestDir::new("kms-hot-cfg");
    let kms_sock = dir.0.join("kms");
    let events = Arc::new(RecordedEvents::default());
    let (senders, receivers) = KmsServer::prepare_channels();
    let backend = Arc::new(MockBackend {
        next_2d: AtomicU32::new(0x8000_0001),
        open_cbs: Mutex::new(HashMap::new()),
        uploaded_2d: Mutex::new(Vec::new()),
        submitted_scenes: Mutex::new(Vec::new()),
        submitted_kms_sizes: Mutex::new(Vec::new()),
        on_frame_result: senders.frame_result_sender(),
        on_vblank: senders.vblank_notifier(),
    });
    let server = KmsServer::start(
        kms_sock.clone(),
        Arc::clone(&backend) as Arc<dyn GraphicsBackend>,
        Arc::clone(&events) as Arc<dyn KmsEvents>,
        KmsDisplayConfig {
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            scale: 1.0,
            phys_width_mm: 600,
            phys_height_mm: 340,
        },
        &DmabufFormatSet::default(),
        receivers,
        &tokio::runtime::Handle::current(),
    )
    .expect("start KmsServer");

    // Hot configure_display while detached must NOT flip attached to true.
    server.configure_display(KmsDisplayConfig {
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale: 1.0,
        phys_width_mm: 600,
        phys_height_mm: 340,
    });
    tokio::time::sleep(Duration::from_millis(20)).await;

    let sock_path = kms_sock.clone();
    let sock = tokio::task::spawn_blocking(move || {
        let sock = connect_client(&sock_path).expect("connect kms");
        let (hdr, body) = send_rpc_and_recv(&sock, KMS_OP_GET_DISPLAY_INFO, 1, &[], &[]);
        assert_eq!(hdr.flags, 0);
        let (info, _) = KmsDisplayInfoHeader::read_from_prefix(&body).expect("info");
        assert_eq!((info.width, info.height, info.flags & 1), (1920, 1080, 0));
        sock
    })
    .await
    .unwrap();

    server.set_attached(true);
    let sock = tokio::task::spawn_blocking(move || {
        let mut ev_buf = vec![0u8; 4096];
        let mut next_op = |s: &OwnedFd| -> u32 {
            let (n, _) = recv_packet_blocking(s.as_fd(), &mut ev_buf).expect("recv ev");
            decode_header(&ev_buf[..n]).unwrap().0.op
        };
        assert_eq!(next_op(&sock), KMS_EVENT_DISPLAY_CHANGED);

        for (req_id, fb_id, res, w, h) in [(2, 10, 0x501, 1920, 1080), (3, 20, 0x502, 2560, 1440)] {
            let add = make_add_fb(
                fb_id,
                KMS_BUF_KIND_VIRTGPU_RES,
                res,
                w,
                h,
                DRM_FORMAT_ABGR8888,
                0,
            );
            assert_eq!(
                send_rpc_and_recv(&sock, KMS_OP_ADD_FB, req_id, add.as_bytes(), &[])
                    .0
                    .flags,
                0
            );
        }
        let commit1 = make_single_plane_commit(1, 10, 1920, 1080);
        assert_eq!(
            send_rpc_and_recv(&sock, KMS_OP_ATOMIC_COMMIT, 4, &commit1, &[])
                .0
                .flags,
            0
        );
        assert_eq!(next_op(&sock), KMS_EVENT_FLIP_COMPLETE);
        sock
    })
    .await
    .unwrap();
    assert!(events.surface_presented.load(Ordering::Acquire));

    // Hot switch 1080p -> 1440p@120Hz in place: attached & surface_presented stay true,
    // stale 1080p commit is paced, and matching 1440p commit carries (2560, 1440).
    server.configure_display(KmsDisplayConfig {
        width: 2560,
        height: 1440,
        refresh_mhz: 120_000,
        scale: 1.5,
        phys_width_mm: 600,
        phys_height_mm: 340,
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(events.surface_presented.load(Ordering::Acquire));

    let _sock = tokio::task::spawn_blocking(move || {
        let mut ev_buf = vec![0u8; 4096];
        let (n, _) = recv_packet_blocking(sock.as_fd(), &mut ev_buf).expect("hot cfg ev");
        let (hdr, body) = decode_header(&ev_buf[..n]).unwrap();
        assert_eq!(hdr.op, KMS_EVENT_DISPLAY_CHANGED);
        let (info, _) = KmsDisplayInfoHeader::read_from_prefix(body).expect("info");
        assert_eq!(
            (info.width, info.height, info.refresh_mhz, info.flags & 1),
            (2560, 1440, 120_000, 1)
        );

        for (req_id, cid, fb, w, h) in [(5, 2, 10, 1920, 1080), (6, 3, 20, 2560, 1440)] {
            let commit = make_single_plane_commit(cid, fb, w, h);
            assert_eq!(
                send_rpc_and_recv(&sock, KMS_OP_ATOMIC_COMMIT, req_id, &commit, &[])
                    .0
                    .flags,
                0
            );
            let (n, _) = recv_packet_blocking(sock.as_fd(), &mut ev_buf).expect("flip");
            assert_eq!(
                decode_header(&ev_buf[..n]).unwrap().0.op,
                KMS_EVENT_FLIP_COMPLETE
            );
        }
        sock
    })
    .await
    .unwrap();

    let sizes: Vec<(u32, u32)> = backend
        .submitted_kms_sizes
        .lock()
        .unwrap()
        .iter()
        .map(|&(_, w, h)| (w, h))
        .collect();
    assert_eq!(sizes, vec![(1920, 1080), (2560, 1440)]);
    server.shutdown().await;
}
