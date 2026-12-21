//! Host unit tests covering `HW_AHB` zero-copy fanout, multi-consumer AHB leasing with unique
//! lease generations, release-fence merging, buffer unregistration, and passthrough fence forwarding.

use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use asl_dbus::Errno;
use asl_dbus_contracts::camera::{CAM_PIXFMT_NV12, CAM_STREAM_MODE_HW_AHB};
use asl_foundation::sync::lock_unpoison;
use asl_media::ahb_pool::{AhbPoolReceiver, AhbPoolSender, ReceivedAhbFrame};
use asl_media::seqpacket::{create_seqpacket_pair, create_stream_pair};
use rustix::pipe::pipe;
use zbus::OwnedFd as ZbusOwnedFd;

use crate::hw_pool::{HW_POOL_SLOTS, HwFrameRef, HwLeaseTracker, PassthroughFrame, UprightPool};
use crate::protocol::CameraHost;
use crate::server::{CameraServer, HwStreamFactory};

use super::{
    MockAhbHandle, MockCameraHost, MockHwFactory, MockTransport, connect_camera_proxy, next_item,
    sample_devices, temp_socket_path,
};

#[tokio::test]
async fn hw_ahb_pool_fanout_multi_lease_and_release_fence_roundtrip() {
    let sock_path = temp_socket_path("hw-ahb");
    let host = MockCameraHost::ok(Some(0xDEAD_BEEF));
    let hw_factory = Arc::new(MockHwFactory::default());
    let server = Arc::new(
        CameraServer::start(
            sock_path.clone(),
            sample_devices(),
            Arc::clone(&host) as Arc<dyn CameraHost>,
            Arc::new(MockTransport),
            Arc::clone(&hw_factory) as Arc<dyn HwStreamFactory<MockTransport>>,
        )
        .expect("start server"),
    );

    let (rx_tx, rx_frames) = mpsc::channel::<ReceivedAhbFrame<MockAhbHandle>>();
    let evicted = Arc::new(Mutex::new(Vec::<(u64, u64)>::new()));
    let evicted_cb = Arc::clone(&evicted);
    let receiver = AhbPoolReceiver::new(
        Arc::new(MockTransport),
        move |frame| {
            let _ = rx_tx.send(frame);
        },
        move |_, pool_id, buf_id| lock_unpoison(&evicted_cb).push((pool_id, buf_id)),
    );
    let (ctrl_prod, ctrl_cons) = create_seqpacket_pair().expect("ctrl");
    let (side_prod, side_cons) = create_stream_pair().expect("side");
    let cons_ch = receiver.add_peer(ctrl_cons, side_cons).expect("add_peer");

    let (conn1, p1) = connect_camera_proxy(&sock_path).await;
    let (conn2, p2) = connect_camera_proxy(&sock_path).await;
    let mut fr1 = p1.receive_frame_ready().await.expect("fr1");
    let mut fr2 = p2.receive_frame_ready().await.expect("fr2");

    let peer_id = p1
        .attach_ahb_consumer(ZbusOwnedFd::from(ctrl_prod), ZbusOwnedFd::from(side_prod))
        .await
        .expect("attach_ahb_consumer");

    for p in [&p1, &p2] {
        p.start_stream(0, CAM_STREAM_MODE_HW_AHB, CAM_PIXFMT_NV12, 1280, 720, 30, 2)
            .await
            .expect("start HW_AHB");
        p.queue_slot(0).await.expect("queue_slot");
    }

    server.update_stream_transform(0, 180, false);
    let hw_state = hw_factory.take_last();
    assert_eq!(
        *lock_unpoison(&hw_state.transforms),
        vec![(90, false), (180, false)]
    );

    let ticket = hw_state
        .pool
        .try_acquire_write_slot()
        .expect("alloc slot")
        .expect("free slot");
    assert_eq!(ticket.slot_idx, 0);
    let (acq_r, _acq_w) = pipe().expect("acq pipe");
    let frame_ref = hw_state.pool.commit_write_slot(0, Some(acq_r));
    (hw_state.on_frame)(frame_ref, 999_000);

    for fr in [&mut fr1, &mut fr2] {
        let sig = next_item(fr).await.expect("hw frame signal");
        let args = sig.args().expect("args");
        assert_eq!((args.width, args.height, args.fence.len()), (1280, 720, 1));
    }
    assert_eq!(hw_state.pool.slot_counts(0), (2, 0));

    let (pool1, buf1, gen1, _, _) = p1.lease_slot(0, peer_id).await.expect("lease 1");
    let (pool2, buf2, gen2, _, _) = p2.lease_slot(0, peer_id).await.expect("lease 2");
    assert_eq!((pool1, buf1), (pool2, buf2));
    assert_ne!(gen1, gen2);
    assert_eq!(hw_state.pool.slot_counts(0), (2, 2));

    let bad_err = p1.lease_slot(0, 9999).await.expect_err("bad peer");
    assert_eq!(bad_err.errno(), Errno::ENOENT);

    let f1 = rx_frames.recv_timeout(Duration::from_secs(2)).expect("f1");
    let f2 = rx_frames.recv_timeout(Duration::from_secs(2)).expect("f2");
    let (rel_r, _rel_w) = pipe().expect("rel pipe");
    receiver
        .release_lease(cons_ch, f1.pool_id, f1.buf_id, f1.generation, Some(rel_r))
        .expect("rel1");
    receiver
        .release_lease(cons_ch, f2.pool_id, f2.buf_id, f2.generation, None)
        .expect("rel2");

    p1.queue_slot(0).await.expect("requeue 1");
    p2.queue_slot(0).await.expect("requeue 2");
    for _ in 0..100 {
        if hw_state.pool.slot_counts(0) == (0, 0) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(hw_state.pool.slot_counts(0), (0, 0));
    assert!(hw_state.pool.has_last_release_fence(0));

    drop((fr1, p1, conn1));
    drop((fr2, p2, conn2));
    for _ in 0..100 {
        if !lock_unpoison(&evicted).is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!lock_unpoison(&evicted).is_empty());

    drop(receiver);
    server.shutdown().await;
}

#[test]
fn passthrough_frame_forwards_release_fence_on_lease_completion() {
    let tracker = Arc::new(HwLeaseTracker::<MockTransport>::new());
    let tracker_cb = Arc::clone(&tracker);
    let sender = AhbPoolSender::new(
        Arc::new(MockTransport),
        move |pool_id, buf_id, generation, fence| {
            tracker_cb.on_released(pool_id, buf_id, generation, fence);
        },
    );
    let (rx_tx, rx_frames) = mpsc::channel();
    let receiver = AhbPoolReceiver::new(
        Arc::new(MockTransport),
        move |f| {
            let _ = rx_tx.send(f);
        },
        |_, _, _| {},
    );
    let (cp, cc) = create_seqpacket_pair().expect("ctrl");
    let (sp, sc) = create_stream_pair().expect("side");
    let peer_id = sender.add_peer(cp, sp).expect("sender peer");
    let cons_ch = receiver.add_peer(cc, sc).expect("receiver peer");

    let recorded = Arc::new(Mutex::new(Vec::<i32>::new()));
    let recorded_cb = Arc::clone(&recorded);
    let pt = PassthroughFrame::new(
        MockAhbHandle {
            token: 55,
            width: 640,
            height: 480,
        },
        None,
        move |fd| lock_unpoison(&recorded_cb).push(fd.as_raw_fd()),
    );
    let frame = HwFrameRef::<MockTransport>::from_passthrough(77, 55, 1, 640, 480, pt);
    let info = tracker
        .lease_frame(&sender, peer_id, &frame)
        .expect("lease passthrough");
    assert_eq!(
        (info.pool_id, info.buf_id, info.width, info.height),
        (77, 55, 640, 480)
    );

    let got = rx_frames.recv_timeout(Duration::from_secs(2)).expect("rx");
    let (rel_r, _rel_w) = pipe().expect("rel");
    receiver
        .release_lease(
            cons_ch,
            got.pool_id,
            got.buf_id,
            got.generation,
            Some(rel_r),
        )
        .expect("release");

    for _ in 0..100 {
        if !lock_unpoison(&recorded).is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(lock_unpoison(&recorded).len(), 1);
}

#[tokio::test]
async fn hw_stream_rejects_mismatched_resolution_for_second_client() {
    let sock_path = temp_socket_path("hw-res-mismatch");
    let host = MockCameraHost::ok(Some(0xDEAD_BEEF));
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

    let (_conn1, p1) = connect_camera_proxy(&sock_path).await;
    let (_conn2, p2) = connect_camera_proxy(&sock_path).await;
    p1.start_stream(0, CAM_STREAM_MODE_HW_AHB, CAM_PIXFMT_NV12, 1280, 720, 30, 2)
        .await
        .expect("client 1 start");

    let err = p2
        .start_stream(0, CAM_STREAM_MODE_HW_AHB, CAM_PIXFMT_NV12, 640, 480, 30, 2)
        .await
        .expect_err("mismatched HW resolution must be rejected");
    assert_eq!(err.errno(), Errno::EBUSY);

    p1.stop_stream().await.expect("stop");
    server.shutdown().await;
}

#[tokio::test]
async fn start_stream_rollback_drops_hw_handle_outside_streams_lock() {
    use std::sync::Weak;

    struct ReentrantDropHandle {
        server_weak: Weak<CameraServer<MockTransport>>,
    }

    impl crate::server::HwStreamHandle for ReentrantDropHandle {
        fn window_ptr(&self) -> u64 {
            0xCAFE_BABE
        }
        fn update_transform(&self, _rotation_deg: u32, _mirror_h: bool) {}
    }

    impl Drop for ReentrantDropHandle {
        fn drop(&mut self) {
            // Simulates `AndroidHwStream::drop` joining `asl-cam-gl-*` while that thread acquires
            // `CameraServer::streams`. If rollback drops this handle inside `self.streams` lock,
            // this thread join deadlocks immediately.
            let weak = self.server_weak.clone();
            std::thread::spawn(move || {
                if let Some(srv) = weak.upgrade() {
                    srv.update_stream_transform(0, 90, false);
                }
            })
            .join()
            .expect("join reentrant drop helper");
        }
    }

    struct ReentrantDropFactory {
        server_slot: Mutex<Option<Weak<CameraServer<MockTransport>>>>,
    }

    impl HwStreamFactory<MockTransport> for ReentrantDropFactory {
        fn start_hw_stream(
            &self,
            _params: crate::server::HwStartParams,
            _ahb_sender: Arc<AhbPoolSender<MockTransport>>,
            _on_frame: crate::server::HwFrameSink<MockTransport>,
        ) -> Result<Box<dyn crate::server::HwStreamHandle>, String> {
            let server_weak = lock_unpoison(&self.server_slot)
                .clone()
                .expect("server slot initialized");
            Ok(Box::new(ReentrantDropHandle { server_weak }))
        }
    }

    let sock_path = temp_socket_path("hw-rollback-lock");
    let host = MockCameraHost::failing(crate::protocol::CameraError::Busy {
        reason: "camerax bind failed".to_owned(),
    });
    let factory = Arc::new(ReentrantDropFactory {
        server_slot: Mutex::new(None),
    });
    let server = Arc::new(
        CameraServer::start(
            sock_path.clone(),
            sample_devices(),
            Arc::clone(&host) as Arc<dyn CameraHost>,
            Arc::new(MockTransport),
            Arc::clone(&factory) as Arc<dyn HwStreamFactory<MockTransport>>,
        )
        .expect("start server"),
    );
    *lock_unpoison(&factory.server_slot) = Some(Arc::downgrade(&server));

    let (_conn, proxy) = connect_camera_proxy(&sock_path).await;
    let err = tokio::time::timeout(
        Duration::from_secs(2),
        proxy.start_stream(0, CAM_STREAM_MODE_HW_AHB, CAM_PIXFMT_NV12, 1280, 720, 30, 2),
    )
    .await
    .expect("rollback must not deadlock on self.streams lock")
    .expect_err("expected EBUSY from failing host");
    assert_eq!(err.errno(), Errno::EBUSY);
    assert_eq!(server.active_stream_count(), 0);

    server.shutdown().await;
}

#[tokio::test]
async fn force_stop_all_streams_clears_zombie_entries_so_restart_rebinds_host() {
    let sock_path = temp_socket_path("hw-fgs-revoke");
    let host = MockCameraHost::ok(Some(0xDEAD_BEEF));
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

    let (_conn1, p1) = connect_camera_proxy(&sock_path).await;
    let mut err1 = p1.receive_stream_error().await.expect("err1");
    p1.start_stream(0, CAM_STREAM_MODE_HW_AHB, CAM_PIXFMT_NV12, 1280, 720, 30, 2)
        .await
        .expect("initial start");
    assert_eq!(server.active_stream_count(), 1);
    assert_eq!(lock_unpoison(&host.calls).len(), 1);

    // Simulate Android FGS lease revocation tearing down streams in Rust.
    server
        .force_stop_all_streams(crate::protocol::CameraError::PermissionDenied {
            reason: "fgs revoked".to_owned(),
        })
        .await;
    let sig = next_item(&mut err1).await.expect("StreamError signal");
    assert_eq!(sig.args().unwrap().error_name, "dev.asl.Error.EACCES");
    assert_eq!(server.active_stream_count(), 0);

    // A subsequent guest stream start must NOT attach to a zombie entry; it must invoke
    // `host.start_stream` again to re-bind CameraX.
    let (_conn2, p2) = connect_camera_proxy(&sock_path).await;
    p2.start_stream(0, CAM_STREAM_MODE_HW_AHB, CAM_PIXFMT_NV12, 1280, 720, 30, 2)
        .await
        .expect("restart after FGS revocation");
    assert_eq!(server.active_stream_count(), 1);
    assert_eq!(lock_unpoison(&host.calls).len(), 2);

    p2.stop_stream().await.expect("stop");
    server.shutdown().await;
}

#[test]
fn upright_pool_allocates_lazily_reuses_freed_slots_caps_at_max_and_recovers_on_error() {
    let alloc_count = Arc::new(AtomicUsize::new(0));
    let fail_next = Arc::new(AtomicBool::new(false));
    let alloc_cb = Arc::clone(&alloc_count);
    let fail_cb = Arc::clone(&fail_next);

    let pool = UprightPool::<MockTransport>::new(42, HW_POOL_SLOTS, 1280, 720, move |idx| {
        if fail_cb.swap(false, Ordering::AcqRel) {
            return Err(format!("simulated alloc failure at {idx}"));
        }
        let n = alloc_cb.fetch_add(1, Ordering::AcqRel);
        Ok(MockAhbHandle {
            token: 2000 + n as u64,
            width: 1280,
            height: 720,
        })
    });

    // Zero upfront allocations on stream start (passthrough streams stay at 0).
    assert_eq!(alloc_count.load(Ordering::Acquire), 0);
    assert_eq!(pool.allocated_slots(), 0);
    assert!(pool.slot_buf_ids().is_empty());

    // Failure leaves capacity intact for subsequent retries.
    fail_next.store(true, Ordering::Release);
    assert!(pool.try_acquire_write_slot().is_err());
    assert_eq!(pool.allocated_slots(), 0);

    // First blit allocates slot 0; releasing its frame ref lets the next blit reuse slot 0.
    let t0 = pool.try_acquire_write_slot().unwrap().expect("slot 0");
    assert_eq!((t0.slot_idx, t0.buf_id, pool.allocated_slots()), (0, 0, 1));
    let f0 = pool.commit_write_slot(t0.slot_idx, None);
    drop(f0);

    let t0_reused = pool.try_acquire_write_slot().unwrap().expect("reuse 0");
    assert_eq!(t0_reused.slot_idx, 0);
    assert_eq!(alloc_count.load(Ordering::Acquire), 1);

    // Pinning all `HW_POOL_SLOTS` grows lazily up to the cap and then returns `Ok(None)`.
    let mut pinned = vec![pool.commit_write_slot(t0_reused.slot_idx, None)];
    for expected in 1..HW_POOL_SLOTS {
        let t = pool.try_acquire_write_slot().unwrap().expect("new slot");
        assert_eq!(t.slot_idx, expected);
        assert_eq!(pool.allocated_slots(), expected + 1);
        pinned.push(pool.commit_write_slot(t.slot_idx, None));
    }
    assert_eq!(alloc_count.load(Ordering::Acquire), HW_POOL_SLOTS);
    assert!(pool.try_acquire_write_slot().unwrap().is_none());

    // Dropping one pinned frame frees it without further allocations.
    drop(pinned.remove(1));
    let reused = pool.try_acquire_write_slot().unwrap().expect("freed slot");
    assert_eq!(reused.slot_idx, 1);
    assert_eq!(alloc_count.load(Ordering::Acquire), HW_POOL_SLOTS);
    pool.abort_write_slot(reused.slot_idx, None);
}
