//! Host unit tests covering `HW_AHB` zero-copy fanout, multi-consumer AHB leasing with unique
//! lease generations, release-fence merging, buffer unregistration, and passthrough fence forwarding.

use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use asl_abi_camera::{
    CAM_CMD_ATTACH_AHB_CONSUMER, CAM_CMD_LEASE_SLOT, CAM_EVT_FRAME_READY, CAM_PIXFMT_NV12,
    CAM_RESP_LEASE, CAM_RESP_PEER_ID, CAM_STREAM_MODE_HW_AHB, CamEvtFrameReady, CamLeaseSlotReq,
    CamMsgHeader, CamRespLease, CamRespPeerId,
};
use asl_media::ahb_pool::{AhbPoolReceiver, AhbPoolSender, ReceivedAhbFrame};
use asl_media::seqpacket::{connect_seqpacket, create_seqpacket_pair, create_stream_pair};
use asl_media::sync::lock_unpoison;
use rustix::pipe::pipe;
use zerocopy::{FromBytes, IntoBytes};

use crate::bridge::CameraCommandBridge;
use crate::hw_pool::{HwFrameRef, HwLeaseTracker, PassthroughFrame};
use crate::protocol::LINUX_ENOENT;
use crate::server::{CameraServer, HwStreamFactory};

use super::{
    MockAhbHandle, MockHwFactory, MockHwState, MockTransport, queue_slot_cmd, recv_event, rpc_call,
    sample_devices, spawn_auto_ok_host, start_stream_rpc, temp_socket_path,
};

#[tokio::test]
async fn hw_ahb_pool_fanout_multi_lease_and_release_fence_roundtrip() {
    let sock_path = temp_socket_path("hw-ahb");
    let bridge = Arc::new(CameraCommandBridge::new());
    let hw_factory = Arc::new(MockHwFactory::default());
    let server = Arc::new(
        CameraServer::start(
            sock_path.clone(),
            sample_devices(),
            Arc::clone(&bridge),
            Arc::new(MockTransport),
            Arc::clone(&hw_factory) as Arc<dyn HwStreamFactory<MockTransport>>,
            Arc::new(|_| {}),
        )
        .expect("start server"),
    );
    let (_seen, host_task) = spawn_auto_ok_host(Arc::clone(&bridge), Some(0xDEAD_BEEF));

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

    let c1 = connect_seqpacket(&sock_path).expect("c1");
    let c2 = connect_seqpacket(&sock_path).expect("c2");
    let attach = CamMsgHeader {
        opcode: CAM_CMD_ATTACH_AHB_CONSUMER,
        seq: 1,
    };
    let (pr, _) = rpc_call(
        c1.as_fd(),
        attach.as_bytes(),
        &[ctrl_prod.as_fd(), side_prod.as_fd()],
    )
    .await;
    let (pm, _) = CamRespPeerId::read_from_prefix(&pr).expect("peer id");
    assert_eq!((pm.opcode, pm.status), (CAM_RESP_PEER_ID, 0));

    for conn in [&c1, &c2] {
        assert_eq!(
            start_stream_rpc(
                conn.as_fd(),
                2,
                CAM_STREAM_MODE_HW_AHB,
                CAM_PIXFMT_NV12,
                1280,
                720,
            )
            .await,
            0
        );
        queue_slot_cmd(conn.as_fd(), 0);
    }
    tokio::time::sleep(Duration::from_millis(20)).await;

    server.update_stream_transform(0, 180, false);
    let hw_state = hw_factory.take_last();
    assert_eq!(
        *lock_unpoison(&hw_state.transforms),
        vec![(90, false), (180, false)]
    );

    let ticket = hw_state.pool.try_acquire_write_slot().expect("free slot");
    assert_eq!(ticket.slot_idx, 0);
    let (acq_r, _acq_w) = pipe().expect("acq pipe");
    let frame_ref = hw_state.pool.commit_write_slot(0, Some(acq_r));
    (hw_state.on_frame)(frame_ref, 999_000);

    for conn in [&c1, &c2] {
        let (ev_bytes, ev_fds) = recv_event(conn.as_fd()).await;
        let (ev, _) = CamEvtFrameReady::read_from_prefix(&ev_bytes).expect("hw evt");
        assert_eq!(
            (ev.opcode, ev.width, ev.height, ev.has_fence),
            (CAM_EVT_FRAME_READY, 1280, 720, 1)
        );
        assert_eq!(ev_fds.len(), 1);
    }
    assert_eq!(hw_state.pool.slot_counts(0), (2, 0));

    verify_concurrent_leases_and_cleanup(
        c1, c2, pm.peer_id, cons_ch, &receiver, &rx_frames, &hw_state, &evicted,
    )
    .await;

    drop(receiver);
    server.shutdown().await;
    host_task.await.expect("host task");
}

#[allow(
    clippy::too_many_arguments,
    reason = "test helper sharing socket handles, receiver channel, and pool assertions"
)]
async fn verify_concurrent_leases_and_cleanup(
    c1: OwnedFd,
    c2: OwnedFd,
    peer_id: u64,
    cons_ch: u64,
    receiver: &AhbPoolReceiver<MockTransport>,
    rx_frames: &mpsc::Receiver<ReceivedAhbFrame<MockAhbHandle>>,
    hw_state: &MockHwState,
    evicted: &Mutex<Vec<(u64, u64)>>,
) {
    let lease_req = CamLeaseSlotReq {
        opcode: CAM_CMD_LEASE_SLOT,
        seq: 3,
        slot_index: 0,
        reserved: 0,
        peer_id,
    };
    let (lm1, _) =
        CamRespLease::read_from_prefix(&rpc_call(c1.as_fd(), lease_req.as_bytes(), &[]).await.0)
            .unwrap();
    let (lm2, _) =
        CamRespLease::read_from_prefix(&rpc_call(c2.as_fd(), lease_req.as_bytes(), &[]).await.0)
            .unwrap();
    assert_eq!((lm1.opcode, lm1.status, lm2.status), (CAM_RESP_LEASE, 0, 0));
    assert_eq!((lm1.pool_id, lm1.buf_id), (lm2.pool_id, lm2.buf_id));
    assert_ne!(lm1.generation, lm2.generation);
    assert_eq!(hw_state.pool.slot_counts(0), (2, 2));

    let bad_req = CamLeaseSlotReq {
        peer_id: 9999,
        ..lease_req
    };
    let (bad, _) =
        CamRespLease::read_from_prefix(&rpc_call(c1.as_fd(), bad_req.as_bytes(), &[]).await.0)
            .unwrap();
    assert_eq!(bad.status, -LINUX_ENOENT);

    let f1 = rx_frames.recv_timeout(Duration::from_secs(2)).expect("f1");
    let f2 = rx_frames.recv_timeout(Duration::from_secs(2)).expect("f2");
    let (rel_r, _rel_w) = pipe().expect("rel pipe");
    receiver
        .release_lease(cons_ch, f1.pool_id, f1.buf_id, f1.generation, Some(rel_r))
        .expect("rel1");
    receiver
        .release_lease(cons_ch, f2.pool_id, f2.buf_id, f2.generation, None)
        .expect("rel2");

    queue_slot_cmd(c1.as_fd(), 0);
    queue_slot_cmd(c2.as_fd(), 0);
    for _ in 0..100 {
        if hw_state.pool.slot_counts(0) == (0, 0) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(hw_state.pool.slot_counts(0), (0, 0));
    assert!(hw_state.pool.has_last_release_fence(0));

    drop(c1);
    drop(c2);
    for _ in 0..100 {
        if !lock_unpoison(evicted).is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!lock_unpoison(evicted).is_empty());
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
