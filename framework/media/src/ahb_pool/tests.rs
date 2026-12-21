//! Host unit tests for `ahb_pool`: once-only registration, multi-peer namespace isolation,
//! multi-consumer refcounting, explicit `Unregister`, peer EOF auto-release/purge, bad magic /
//! truncated side-channel teardown isolation, and `MAX_IMPORTED_PER_PEER` LRU eviction.

use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use rustix::pipe::pipe;

use crate::seqpacket::{create_seqpacket_pair, create_stream_pair};

use super::wire::{AHB_SIDE_MAGIC, AhbSideHeader};
use super::{
    AhbBufferMeta, AhbFrameMeta, AhbLeaseRequest, AhbPoolReceiver, AhbPoolSender, AhbTransport,
    MAX_IMPORTED_PER_PEER, ReceivedAhbFrame, alloc_pool_id,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MockAhb {
    tag: u64,
    meta: AhbBufferMeta,
}

impl MockAhb {
    fn new(tag: u64, width: u32, height: u32) -> Self {
        Self {
            tag,
            meta: AhbBufferMeta {
                width,
                height,
                format: 1,
                usage: 0x300,
            },
        }
    }
}

#[derive(Default)]
struct MockTransport {
    sends: AtomicUsize,
    recvs: AtomicUsize,
}

impl AhbTransport for MockTransport {
    type Handle = MockAhb;

    fn describe(&self, handle: &Self::Handle) -> AhbBufferMeta {
        handle.meta
    }

    fn send_handle(&self, side_fd: RawFd, handle: &Self::Handle) -> io::Result<()> {
        let mut buf = [0u8; 28];
        buf[0..8].copy_from_slice(&handle.tag.to_le_bytes());
        buf[8..12].copy_from_slice(&handle.meta.width.to_le_bytes());
        buf[12..16].copy_from_slice(&handle.meta.height.to_le_bytes());
        buf[16..20].copy_from_slice(&handle.meta.format.to_le_bytes());
        buf[20..28].copy_from_slice(&handle.meta.usage.to_le_bytes());
        write_exact_raw(side_fd, &buf)?;
        self.sends.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }

    fn recv_handle(&self, side_fd: RawFd) -> io::Result<Self::Handle> {
        let mut buf = [0u8; 28];
        read_exact_raw(side_fd, &mut buf)?;
        self.recvs.fetch_add(1, Ordering::AcqRel);
        Ok(MockAhb {
            tag: u64::from_le_bytes(buf[0..8].try_into().expect("8 bytes")),
            meta: AhbBufferMeta {
                width: u32::from_le_bytes(buf[8..12].try_into().expect("4 bytes")),
                height: u32::from_le_bytes(buf[12..16].try_into().expect("4 bytes")),
                format: u32::from_le_bytes(buf[16..20].try_into().expect("4 bytes")),
                usage: u64::from_le_bytes(buf[20..28].try_into().expect("8 bytes")),
            },
        })
    }
}

fn write_exact_raw(fd: RawFd, buf: &[u8]) -> io::Result<()> {
    let mut off = 0usize;
    while off < buf.len() {
        // SAFETY: `fd` is an open socket and `&buf[off..]` is readable.
        let rc = unsafe { libc::write(fd, buf[off..].as_ptr().cast(), buf.len() - off) };
        match rc.cmp(&0) {
            std::cmp::Ordering::Greater => off += rc as usize,
            std::cmp::Ordering::Equal => {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "eof"));
            }
            std::cmp::Ordering::Less => {
                let err = io::Error::last_os_error();
                if err.kind() != io::ErrorKind::Interrupted {
                    return Err(err);
                }
            }
        }
    }
    Ok(())
}

fn read_exact_raw(fd: RawFd, buf: &mut [u8]) -> io::Result<()> {
    let mut off = 0usize;
    while off < buf.len() {
        // SAFETY: `fd` is an open socket and `&mut buf[off..]` is writable.
        let rc = unsafe { libc::read(fd, buf[off..].as_mut_ptr().cast(), buf.len() - off) };
        match rc.cmp(&0) {
            std::cmp::Ordering::Greater => off += rc as usize,
            std::cmp::Ordering::Equal => {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof"));
            }
            std::cmp::Ordering::Less => {
                let err = io::Error::last_os_error();
                if err.kind() != io::ErrorKind::Interrupted {
                    return Err(err);
                }
            }
        }
    }
    Ok(())
}

fn lease_req(
    pool_id: u64,
    buf_id: u64,
    generation: u64,
    handle: MockAhb,
) -> AhbLeaseRequest<MockAhb> {
    AhbLeaseRequest {
        pool_id,
        buf_id,
        generation,
        handle,
        meta: AhbFrameMeta::default(),
        acquire_fence: None,
    }
}

fn connect_pair(
    sender: &AhbPoolSender<MockTransport>,
    receiver: &AhbPoolReceiver<MockTransport>,
) -> (u64, u64) {
    let (s_ctrl, r_ctrl) = create_seqpacket_pair().expect("ctrl pair");
    let (s_side, r_side) = create_stream_pair().expect("side pair");
    let peer_id = sender.add_peer(s_ctrl, s_side).expect("sender add_peer");
    let ch_id = receiver
        .add_peer(r_ctrl, r_side)
        .expect("receiver add_peer");
    (peer_id, ch_id)
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    pred()
}

#[test]
fn once_only_registration_across_repeated_frames_and_fence_roundtrip() {
    let transport = Arc::new(MockTransport::default());
    let (rel_tx, rel_rx) = mpsc::channel::<(u64, u64, u64, bool)>();
    let (frm_tx, frm_rx) = mpsc::channel::<ReceivedAhbFrame<MockAhb>>();

    let sender = AhbPoolSender::new(Arc::clone(&transport), move |p, b, g, fence| {
        let _ = rel_tx.send((p, b, g, fence.is_some()));
    });
    let receiver = AhbPoolReceiver::new(
        Arc::clone(&transport),
        move |frame| {
            let _ = frm_tx.send(frame);
        },
        |_, _, _| {},
    );

    let (peer_id, ch_id) = connect_pair(&sender, &receiver);
    let pool_id = alloc_pool_id();
    assert!(pool_id >= 1);
    assert!(alloc_pool_id() > pool_id);

    let ahb = MockAhb::new(777, 1280, 720);
    for generation in 1..=5u64 {
        let (acq_r, _acq_w) = pipe().expect("acq pipe");
        let meta = AhbFrameMeta {
            crop: [0, 0, 1280, 720],
            dataspace: 0x101,
        };
        sender
            .lease_to_peer(
                peer_id,
                AhbLeaseRequest {
                    pool_id,
                    buf_id: 10,
                    generation,
                    handle: ahb,
                    meta,
                    acquire_fence: Some(acq_r),
                },
            )
            .expect("lease");

        let frame = frm_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("recv frame");
        assert_eq!(frame.peer_channel_id, ch_id);
        assert_eq!(frame.pool_id, pool_id);
        assert_eq!(frame.buf_id, 10);
        assert_eq!(frame.generation, generation);
        assert_eq!(frame.handle, ahb);
        assert_eq!(frame.crop, [0, 0, 1280, 720]);
        assert_eq!(frame.dataspace, 0x101);
        assert!(frame.acquire_fence.is_some());

        let (rel_r, _rel_w) = pipe().expect("rel pipe");
        receiver
            .release_lease(ch_id, pool_id, 10, generation, Some(rel_r))
            .expect("release");

        let released = rel_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("recv release");
        assert_eq!(released, (pool_id, 10, generation, true));
    }

    assert_eq!(transport.sends.load(Ordering::Acquire), 1);
    assert_eq!(transport.recvs.load(Ordering::Acquire), 1);
}

#[test]
fn multi_peer_namespace_isolation() {
    let transport = Arc::new(MockTransport::default());
    let (frm_tx, frm_rx) = mpsc::channel::<ReceivedAhbFrame<MockAhb>>();
    let receiver = AhbPoolReceiver::new(
        Arc::clone(&transport),
        move |f| {
            let _ = frm_tx.send(f);
        },
        |_, _, _| {},
    );

    let sender_a = AhbPoolSender::new(Arc::clone(&transport), |_, _, _, _| {});
    let sender_b = AhbPoolSender::new(Arc::clone(&transport), |_, _, _, _| {});
    let (pid_a, ch_a) = connect_pair(&sender_a, &receiver);
    let (pid_b, ch_b) = connect_pair(&sender_b, &receiver);
    assert_ne!(ch_a, ch_b);

    // Both senders deliberately reuse identical (pool_id=1, buf_id=42) with different buffers.
    let ahb_a = MockAhb::new(1001, 1920, 1080);
    let ahb_b = MockAhb::new(2002, 640, 480);
    sender_a
        .lease_to_peer(pid_a, lease_req(1, 42, 1, ahb_a))
        .expect("lease a");
    sender_b
        .lease_to_peer(pid_b, lease_req(1, 42, 1, ahb_b))
        .expect("lease b");

    let f1 = frm_rx.recv_timeout(Duration::from_secs(2)).expect("f1");
    let f2 = frm_rx.recv_timeout(Duration::from_secs(2)).expect("f2");
    assert_ne!(f1.peer_channel_id, f2.peer_channel_id);
    assert_eq!(
        receiver.get_imported(ch_a, 1, 42).map(|(h, _)| h),
        Some(ahb_a)
    );
    assert_eq!(
        receiver.get_imported(ch_b, 1, 42).map(|(h, _)| h),
        Some(ahb_b)
    );
}

#[test]
fn multi_consumer_refcounting_waits_for_all_peers_and_merges_fences() {
    let transport = Arc::new(MockTransport::default());
    let (frm_tx, frm_rx) = mpsc::channel::<ReceivedAhbFrame<MockAhb>>();
    let (rel_tx, rel_rx) = mpsc::channel::<(u64, u64, u64, Option<OwnedFd>)>();
    let receiver = AhbPoolReceiver::new(
        Arc::clone(&transport),
        move |f| {
            let _ = frm_tx.send(f);
        },
        |_, _, _| {},
    );
    let multi_sender = AhbPoolSender::new(Arc::clone(&transport), move |p, b, g, f| {
        let _ = rel_tx.send((p, b, g, f));
    });
    let (p1, c1) = connect_pair(&multi_sender, &receiver);
    let (p2, c2) = connect_pair(&multi_sender, &receiver);

    let shared = MockAhb::new(3003, 800, 600);
    let count = multi_sender
        .lease_to_peers(&[p1, p2], lease_req(9, 7, 1, shared))
        .expect("multi lease");
    assert_eq!(count, 2);
    let _ = frm_rx.recv_timeout(Duration::from_secs(2)).expect("m1");
    let _ = frm_rx.recv_timeout(Duration::from_secs(2)).expect("m2");

    // Peer 1 releases with a signaled fence: refcount is still 1 so on_released must NOT fire.
    let (r1, w1) = pipe().expect("p1");
    rustix::io::write(&w1, &[1u8]).expect("signal p1");
    receiver
        .release_lease(c1, 9, 7, 1, Some(r1))
        .expect("rel c1");
    assert!(rel_rx.recv_timeout(Duration::from_millis(80)).is_err());

    // Peer 2 releases: refcount hits 0 and on_released fires once.
    let (r2, _w2) = pipe().expect("p2");
    receiver
        .release_lease(c2, 9, 7, 1, Some(r2))
        .expect("rel c2");
    let (p, b, g, f) = rel_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("final rel");
    assert_eq!((p, b, g), (9, 7, 1));
    assert!(f.is_some());
}

#[test]
fn explicit_unregister_evicts_and_allows_reregistration() {
    let transport = Arc::new(MockTransport::default());
    let (frm_tx, frm_rx) = mpsc::channel::<ReceivedAhbFrame<MockAhb>>();
    let (ev_tx, ev_rx) = mpsc::channel::<(u64, u64, u64)>();

    let sender = AhbPoolSender::new(Arc::clone(&transport), |_, _, _, _| {});
    let receiver = AhbPoolReceiver::new(
        Arc::clone(&transport),
        move |f| {
            let _ = frm_tx.send(f);
        },
        move |ch, p, b| {
            let _ = ev_tx.send((ch, p, b));
        },
    );
    let (peer_id, ch_id) = connect_pair(&sender, &receiver);

    let ahb_v1 = MockAhb::new(11, 640, 480);
    sender
        .lease_to_peer(peer_id, lease_req(5, 1, 1, ahb_v1))
        .expect("lease v1");
    let _ = frm_rx.recv_timeout(Duration::from_secs(2)).expect("v1");
    receiver
        .release_lease(ch_id, 5, 1, 1, None)
        .expect("rel v1");
    assert_eq!(receiver.imported_count(ch_id), 1);

    sender.unregister_buffer(5, 1);
    let evicted = ev_rx.recv_timeout(Duration::from_secs(2)).expect("evicted");
    assert_eq!(evicted, (ch_id, 5, 1));
    assert!(receiver.get_imported(ch_id, 5, 1).is_none());

    // Re-leasing (5, 1) with resized handle registers again on side_fd.
    let ahb_v2 = MockAhb::new(22, 1920, 1080);
    sender
        .lease_to_peer(peer_id, lease_req(5, 1, 2, ahb_v2))
        .expect("lease v2");
    let f2 = frm_rx.recv_timeout(Duration::from_secs(2)).expect("v2");
    assert_eq!(f2.handle, ahb_v2);
    assert_eq!(transport.sends.load(Ordering::Acquire), 2);
}

#[test]
fn peer_eof_auto_releases_sender_leases_and_purges_receiver_table() {
    let transport = Arc::new(MockTransport::default());
    let (rel_tx, rel_rx) = mpsc::channel::<(u64, u64, u64)>();
    let (frm_tx, frm_rx) = mpsc::channel::<ReceivedAhbFrame<MockAhb>>();
    let (ev_tx, ev_rx) = mpsc::channel::<(u64, u64, u64)>();

    // Part 1: Receiver dies with an unreleased lease -> sender auto-releases it.
    let sender = AhbPoolSender::new(Arc::clone(&transport), move |p, b, g, _| {
        let _ = rel_tx.send((p, b, g));
    });
    {
        let receiver = AhbPoolReceiver::new(
            Arc::clone(&transport),
            move |f| {
                let _ = frm_tx.send(f);
            },
            |_, _, _| {},
        );
        let (peer_id, _ch_id) = connect_pair(&sender, &receiver);
        sender
            .lease_to_peer(peer_id, lease_req(3, 99, 7, MockAhb::new(1, 320, 240)))
            .expect("lease");
        let _ = frm_rx.recv_timeout(Duration::from_secs(2)).expect("frame");
        // Drop receiver without calling release_lease.
    }
    let released = rel_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("auto release on peer EOF");
    assert_eq!(released, (3, 99, 7));

    // Part 2: Sender dies -> receiver purges cached entries and fires on_evicted.
    let (frm2_tx, frm2_rx) = mpsc::channel::<ReceivedAhbFrame<MockAhb>>();
    let receiver = AhbPoolReceiver::new(
        Arc::clone(&transport),
        move |f| {
            let _ = frm2_tx.send(f);
        },
        move |ch, p, b| {
            let _ = ev_tx.send((ch, p, b));
        },
    );
    let ch_id = {
        let ephemeral_sender = AhbPoolSender::new(Arc::clone(&transport), |_, _, _, _| {});
        let (pid, ch) = connect_pair(&ephemeral_sender, &receiver);
        ephemeral_sender
            .lease_to_peer(pid, lease_req(4, 55, 1, MockAhb::new(2, 640, 480)))
            .expect("lease2");
        let _ = frm2_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("frame2");
        ch
    };
    let evicted = ev_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("purge on sender EOF");
    assert_eq!(evicted, (ch_id, 4, 55));
    assert_eq!(receiver.imported_count(ch_id), 0);
}

fn lease_and_release(
    sender: &AhbPoolSender<MockTransport>,
    receiver: &AhbPoolReceiver<MockTransport>,
    frm_rx: &mpsc::Receiver<ReceivedAhbFrame<MockAhb>>,
    peer: (u64, u64),
    key: (u64, u64, u64),
) {
    let (peer_id, ch_id) = peer;
    let (pool_id, buf_id, generation) = key;
    sender
        .lease_to_peer(
            peer_id,
            lease_req(pool_id, buf_id, generation, MockAhb::new(buf_id, 64, 64)),
        )
        .expect("lease");
    let _ = frm_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("recv frame");
    receiver
        .release_lease(ch_id, pool_id, buf_id, generation, None)
        .expect("release");
}

#[test]
fn bad_magic_side_channel_teardown_does_not_affect_healthy_peer() {
    let transport = Arc::new(MockTransport::default());
    let (frm_tx, frm_rx) = mpsc::channel::<ReceivedAhbFrame<MockAhb>>();
    let receiver = AhbPoolReceiver::with_config(
        Arc::clone(&transport),
        Duration::from_millis(120),
        MAX_IMPORTED_PER_PEER,
        move |f| {
            let _ = frm_tx.send(f);
        },
        |_, _, _| {},
    );
    let healthy_sender = AhbPoolSender::new(Arc::clone(&transport), |_, _, _, _| {});
    let healthy = connect_pair(&healthy_sender, &receiver);
    lease_and_release(&healthy_sender, &receiver, &frm_rx, healthy, (1, 1, 1));

    let (_bad_ctrl_s, bad_ctrl_r) = create_seqpacket_pair().expect("ctrl");
    let (bad_side_s, bad_side_r) = create_stream_pair().expect("side");
    let bad_ch = receiver.add_peer(bad_ctrl_r, bad_side_r).expect("add bad");
    let bad_hdr = AhbSideHeader {
        magic: 0xDEAD_BEEF,
        pool_id: 99,
        buf_id: 1,
        reg_seq: 1,
        width: 16,
        height: 16,
        format: 1,
        usage: 0,
    };
    write_exact_raw(bad_side_s.as_raw_fd(), &bad_hdr.encode()).expect("write bad magic");
    assert!(wait_until(Duration::from_secs(2), || !receiver.has_peer(bad_ch)));

    assert!(receiver.has_peer(healthy.1));
    lease_and_release(&healthy_sender, &receiver, &frm_rx, healthy, (1, 1, 2));
}

#[test]
fn truncated_side_channel_timeout_teardown_purges_peer_and_isolates_healthy() {
    let transport = Arc::new(MockTransport::default());
    let (frm_tx, frm_rx) = mpsc::channel::<ReceivedAhbFrame<MockAhb>>();
    let evicted_log = Arc::new(Mutex::new(Vec::<(u64, u64, u64)>::new()));
    let ev_ref = Arc::clone(&evicted_log);
    let receiver = AhbPoolReceiver::with_config(
        Arc::clone(&transport),
        Duration::from_millis(120),
        MAX_IMPORTED_PER_PEER,
        move |f| {
            let _ = frm_tx.send(f);
        },
        move |ch, p, b| {
            ev_ref.lock().expect("lock").push((ch, p, b));
        },
    );
    let healthy_sender = AhbPoolSender::new(Arc::clone(&transport), |_, _, _, _| {});
    let healthy = connect_pair(&healthy_sender, &receiver);
    lease_and_release(&healthy_sender, &receiver, &frm_rx, healthy, (1, 1, 1));

    let (_bad_ctrl_s, bad_ctrl_r) = create_seqpacket_pair().expect("ctrl2");
    let (bad_side_s, bad_side_r) = create_stream_pair().expect("side2");
    let bad_ch = receiver.add_peer(bad_ctrl_r, bad_side_r).expect("add bad2");
    let ok_hdr = AhbSideHeader {
        magic: AHB_SIDE_MAGIC,
        pool_id: 88,
        buf_id: 7,
        reg_seq: 1,
        width: 64,
        height: 64,
        format: 1,
        usage: 0x300,
    };
    write_exact_raw(bad_side_s.as_raw_fd(), &ok_hdr.encode()).expect("write ok hdr");
    transport
        .send_handle(bad_side_s.as_raw_fd(), &MockAhb::new(88, 64, 64))
        .expect("send handle");
    assert!(wait_until(Duration::from_secs(2), || {
        receiver.imported_count(bad_ch) == 1
    }));
    write_exact_raw(
        bad_side_s.as_raw_fd(),
        &[0x50, 0x42, 0x48, 0x41, 1, 2, 3, 4, 5, 6, 7, 8],
    )
    .expect("write truncated hdr");
    assert!(wait_until(Duration::from_secs(2), || !receiver.has_peer(bad_ch)));
    assert_eq!(receiver.imported_count(bad_ch), 0);
    assert!(evicted_log.lock().expect("lock").contains(&(bad_ch, 88, 7)));

    assert!(receiver.has_peer(healthy.1));
    lease_and_release(&healthy_sender, &receiver, &frm_rx, healthy, (1, 1, 2));
}

#[test]
fn lru_cap_evicts_least_recently_used_unreferenced_entry() {
    let transport = Arc::new(MockTransport::default());
    let (frm_tx, frm_rx) = mpsc::channel::<ReceivedAhbFrame<MockAhb>>();
    let (ev_tx, ev_rx) = mpsc::channel::<(u64, u64, u64)>();

    let sender = AhbPoolSender::new(Arc::clone(&transport), |_, _, _, _| {});
    let receiver = AhbPoolReceiver::new(
        Arc::clone(&transport),
        move |f| {
            let _ = frm_tx.send(f);
        },
        move |ch, p, b| {
            let _ = ev_tx.send((ch, p, b));
        },
    );
    let peer = connect_pair(&sender, &receiver);
    let ch_id = peer.1;
    let pool_id = 77u64;

    for buf_id in 1..=(MAX_IMPORTED_PER_PEER as u64) {
        lease_and_release(&sender, &receiver, &frm_rx, peer, (pool_id, buf_id, 1));
    }
    assert_eq!(receiver.imported_count(ch_id), MAX_IMPORTED_PER_PEER);

    // Touch buf_id=1 so buf_id=2 becomes the least recently used entry.
    lease_and_release(&sender, &receiver, &frm_rx, peer, (pool_id, 1, 2));

    // Register buffer 65 -> must evict buf_id=2 (keeping buf_id=1!).
    let next_id = (MAX_IMPORTED_PER_PEER as u64) + 1;
    lease_and_release(&sender, &receiver, &frm_rx, peer, (pool_id, next_id, 1));

    let evicted = ev_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("lru eviction");
    assert_eq!(evicted, (ch_id, pool_id, 2));
    assert_eq!(receiver.imported_count(ch_id), MAX_IMPORTED_PER_PEER);
    assert!(receiver.get_imported(ch_id, pool_id, 1).is_some());
    assert!(receiver.get_imported(ch_id, pool_id, 2).is_none());
    assert!(receiver.get_imported(ch_id, pool_id, next_id).is_some());
}

#[test]
fn stale_unregister_never_evicts_re_registered_buffer_and_preserves_in_flight_leases() {
    use super::wire::{AhbCtrlMsg, MAX_CTRL_MSG_LEN};
    use crate::seqpacket::send_seqpacket_timeout;

    let transport = Arc::new(MockTransport::default());
    let (frm_tx, frm_rx) = mpsc::channel::<ReceivedAhbFrame<MockAhb>>();
    let receiver = AhbPoolReceiver::new(
        Arc::clone(&transport),
        move |f| {
            let _ = frm_tx.send(f);
        },
        |_, _, _| {},
    );

    use std::os::fd::AsFd;

    let (ctrl_s, ctrl_r) = create_seqpacket_pair().expect("ctrl");
    let (side_s, side_r) = create_stream_pair().expect("side");
    let ch_id = receiver.add_peer(ctrl_r, side_r).expect("add peer");

    // 1. Register v1 (reg_seq=1) on side_fd and deliver Frame(v1) WITHOUT releasing it yet.
    let hdr1 = AhbSideHeader {
        magic: AHB_SIDE_MAGIC,
        pool_id: 10,
        buf_id: 5,
        reg_seq: 1,
        width: 64,
        height: 64,
        format: 1,
        usage: 0x300,
    };
    write_exact_raw(side_s.as_raw_fd(), &hdr1.encode()).expect("write hdr1");
    transport
        .send_handle(side_s.as_raw_fd(), &MockAhb::new(101, 64, 64))
        .expect("send h1");

    let mut wire = [0u8; MAX_CTRL_MSG_LEN];
    let n1 = AhbCtrlMsg::Frame {
        pool_id: 10,
        buf_id: 5,
        reg_seq: 1,
        generation: 1,
        crop: [0, 0, 64, 64],
        dataspace: 0,
        has_acquire_fence: false,
    }
    .encode(&mut wire);
    send_seqpacket_timeout(ctrl_s.as_fd(), &wire[..n1], &[], Duration::from_secs(2))
        .expect("send frame1");
    let f1 = frm_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("recv f1");
    assert_eq!(f1.handle.tag, 101);
    assert_eq!(receiver.in_flight_leases(ch_id, 10, 5), 1);

    // 2. Simulate the side_fd vs ctrl_fd race: side_fd delivers re-registration v2 (reg_seq=2)
    // BEFORE ctrl_fd delivers Unregister(reg_seq=1)!
    let hdr2 = AhbSideHeader {
        magic: AHB_SIDE_MAGIC,
        pool_id: 10,
        buf_id: 5,
        reg_seq: 2,
        width: 128,
        height: 128,
        format: 1,
        usage: 0x300,
    };
    write_exact_raw(side_s.as_raw_fd(), &hdr2.encode()).expect("write hdr2");
    transport
        .send_handle(side_s.as_raw_fd(), &MockAhb::new(202, 128, 128))
        .expect("send h2");
    assert!(wait_until(Duration::from_secs(2), || {
        receiver
            .get_imported(ch_id, 10, 5)
            .is_some_and(|(h, _)| h.tag == 202)
    }));
    // In-flight lease refcount from v1 MUST be preserved across insert_imported_entry.
    assert_eq!(receiver.in_flight_leases(ch_id, 10, 5), 1);

    // 3. Now stale Unregister(reg_seq=1) arrives on ctrl_fd — MUST NOT evict v2 (reg_seq=2)!
    let nu = AhbCtrlMsg::Unregister {
        pool_id: 10,
        buf_id: 5,
        reg_seq: 1,
    }
    .encode(&mut wire);
    send_seqpacket_timeout(ctrl_s.as_fd(), &wire[..nu], &[], Duration::from_secs(2))
        .expect("send unreg1");

    // 4. Subsequent Frame(reg_seq=2) must succeed with handle 202 (never evicted by Unregister(1)).
    let n2 = AhbCtrlMsg::Frame {
        pool_id: 10,
        buf_id: 5,
        reg_seq: 2,
        generation: 2,
        crop: [0, 0, 128, 128],
        dataspace: 0,
        has_acquire_fence: false,
    }
    .encode(&mut wire);
    send_seqpacket_timeout(ctrl_s.as_fd(), &wire[..n2], &[], Duration::from_secs(2))
        .expect("send frame2");
    let f2 = frm_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("recv f2");
    assert_eq!(f2.handle.tag, 202);
    assert_eq!(receiver.in_flight_leases(ch_id, 10, 5), 2);
}

#[test]
fn sender_reaps_finished_peer_threads_on_churn() {
    let transport = Arc::new(MockTransport::default());
    let sender = AhbPoolSender::new(Arc::clone(&transport), |_, _, _, _| {});
    let receiver = AhbPoolReceiver::new(transport, |_| {}, |_, _, _| {});

    for _ in 0..8 {
        let (pid, ch_id) = connect_pair(&sender, &receiver);
        sender.remove_peer(pid);
        receiver.remove_peer(ch_id);
        assert!(wait_until(Duration::from_secs(2), || {
            sender.tracked_thread_count() == 0
        }));
    }
    assert_eq!(sender.tracked_thread_count(), 0);
}

#[test]
fn wire_side_header_golden_bytes_and_roundtrip() {
    use super::wire::SIDE_HEADER_LEN;

    let side = AhbSideHeader {
        magic: AHB_SIDE_MAGIC,
        pool_id: 0x0102_0304_0506_0708,
        buf_id: 0x1112_1314_1516_1718,
        reg_seq: 0x2122_2324_2526_2728,
        width: 0x3132_3334,
        height: 0x4142_4344,
        format: 0x5152_5354,
        usage: 0x6162_6364_6566_6768,
    };
    let expected: [u8; SIDE_HEADER_LEN] = [
        0x50, 0x42, 0x48, 0x41, // magic (0..4)
        0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01, // pool_id (4..12)
        0x18, 0x17, 0x16, 0x15, 0x14, 0x13, 0x12, 0x11, // buf_id (12..20)
        0x28, 0x27, 0x26, 0x25, 0x24, 0x23, 0x22, 0x21, // reg_seq (20..28)
        0x34, 0x33, 0x32, 0x31, // width (28..32)
        0x44, 0x43, 0x42, 0x41, // height (32..36)
        0x54, 0x53, 0x52, 0x51, // format (36..40)
        0x68, 0x67, 0x66, 0x65, 0x64, 0x63, 0x62, 0x61, // usage (40..48)
    ];
    let encoded = side.encode();
    assert_eq!(encoded, expected);
    assert_eq!(AhbSideHeader::decode(&encoded), side);
}

#[test]
fn wire_ctrl_msg_golden_bytes_and_roundtrip() {
    use super::wire::{AhbCtrlMsg, MAX_CTRL_MSG_LEN};

    let frame = AhbCtrlMsg::Frame {
        pool_id: 0x0102_0304_0506_0708,
        buf_id: 0x1112_1314_1516_1718,
        reg_seq: 0x2122_2324_2526_2728,
        generation: 0x3132_3334_3536_3738,
        crop: [-1, 0x0001_0203, 0x0405_0607, -0x0102_0304],
        dataspace: -0x1122_3344,
        has_acquire_fence: true,
    };
    let expected_frame: [u8; 60] = [
        0x01, 0x00, 0x00, 0x00, // tag = FRAME (0..4)
        0x01, 0x00, 0x00, 0x00, // flags = HAS_FENCE (4..8)
        0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01, // pool_id (8..16)
        0x18, 0x17, 0x16, 0x15, 0x14, 0x13, 0x12, 0x11, // buf_id (16..24)
        0x28, 0x27, 0x26, 0x25, 0x24, 0x23, 0x22, 0x21, // reg_seq (24..32)
        0x38, 0x37, 0x36, 0x35, 0x34, 0x33, 0x32, 0x31, // generation (32..40)
        0xFF, 0xFF, 0xFF, 0xFF, // crop[0] (40..44)
        0x03, 0x02, 0x01, 0x00, // crop[1] (44..48)
        0x07, 0x06, 0x05, 0x04, // crop[2] (48..52)
        0xFC, 0xFC, 0xFD, 0xFE, // crop[3] (52..56)
        0xBC, 0xCC, 0xDD, 0xEE, // dataspace (56..60)
    ];
    let mut buf = [0xAAu8; MAX_CTRL_MSG_LEN];
    let n = frame.encode(&mut buf);
    assert_eq!(n, 60);
    assert_eq!(&buf[..n], &expected_frame);
    assert_eq!(&buf[n..], &[0xAA; 4]);
    assert_eq!(AhbCtrlMsg::decode(&buf[..n]).expect("decode frame"), frame);

    let mut frame_no_fence_bytes = expected_frame;
    frame_no_fence_bytes[4] = 0x02;
    assert_eq!(
        AhbCtrlMsg::decode(&frame_no_fence_bytes).expect("decode frame flag mask"),
        AhbCtrlMsg::Frame {
            pool_id: 0x0102_0304_0506_0708,
            buf_id: 0x1112_1314_1516_1718,
            reg_seq: 0x2122_2324_2526_2728,
            generation: 0x3132_3334_3536_3738,
            crop: [-1, 0x0001_0203, 0x0405_0607, -0x0102_0304],
            dataspace: -0x1122_3344,
            has_acquire_fence: false,
        }
    );

    let unreg = AhbCtrlMsg::Unregister {
        pool_id: 0x0102_0304_0506_0708,
        buf_id: 0x1112_1314_1516_1718,
        reg_seq: 0x2122_2324_2526_2728,
    };
    let expected_unreg: [u8; 32] = [
        0x02, 0x00, 0x00, 0x00, // tag = UNREGISTER (0..4)
        0x00, 0x00, 0x00, 0x00, // reserved = 0 (4..8)
        0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01, // pool_id (8..16)
        0x18, 0x17, 0x16, 0x15, 0x14, 0x13, 0x12, 0x11, // buf_id (16..24)
        0x28, 0x27, 0x26, 0x25, 0x24, 0x23, 0x22, 0x21, // reg_seq (24..32)
    ];
    let n = unreg.encode(&mut buf);
    assert_eq!(n, 32);
    assert_eq!(&buf[..n], &expected_unreg);
    assert_eq!(AhbCtrlMsg::decode(&buf[..n]).expect("decode unreg"), unreg);

    let mut unreg_nonzero_reserved = expected_unreg;
    unreg_nonzero_reserved[4..8].copy_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
    assert_eq!(
        AhbCtrlMsg::decode(&unreg_nonzero_reserved).expect("decode unreg reserved"),
        unreg
    );
}

#[test]
fn wire_reply_msg_golden_bytes_and_roundtrip() {
    use super::wire::{AhbReplyMsg, REPLY_MSG_LEN};

    let reply = AhbReplyMsg::Release {
        pool_id: 0x0102_0304_0506_0708,
        buf_id: 0x1112_1314_1516_1718,
        generation: 0x3132_3334_3536_3738,
        has_release_fence: true,
    };
    let expected: [u8; REPLY_MSG_LEN] = [
        0x01, 0x00, 0x00, 0x00, // tag = RELEASE (0..4)
        0x01, 0x00, 0x00, 0x00, // flags = HAS_FENCE (4..8)
        0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01, // pool_id (8..16)
        0x18, 0x17, 0x16, 0x15, 0x14, 0x13, 0x12, 0x11, // buf_id (16..24)
        0x38, 0x37, 0x36, 0x35, 0x34, 0x33, 0x32, 0x31, // generation (24..32)
    ];
    let encoded = reply.encode();
    assert_eq!(encoded, expected);
    assert_eq!(AhbReplyMsg::decode(&encoded).expect("decode reply"), reply);

    let reply_no_fence = AhbReplyMsg::Release {
        pool_id: 0x0102_0304_0506_0708,
        buf_id: 0x1112_1314_1516_1718,
        generation: 0x3132_3334_3536_3738,
        has_release_fence: false,
    };
    let mut expected_no_fence = expected;
    expected_no_fence[4] = 0;
    assert_eq!(reply_no_fence.encode(), expected_no_fence);
    assert_eq!(
        AhbReplyMsg::decode(&expected_no_fence).expect("decode reply no fence"),
        reply_no_fence
    );
}

#[test]
fn wire_decode_rejects_malformed_messages() {
    use super::wire::{AhbCtrlMsg, AhbReplyMsg, REPLY_MSG_LEN};

    for bad_ctrl in [
        &[][..],
        &[1, 0, 0],
        &[1; 59],
        &[1; 61],
        &[2; 31],
        &[2; 33],
        &[99, 0, 0, 0],
    ] {
        let mut bytes = bad_ctrl.to_vec();
        if bytes.len() >= 4 && (bytes[0] == 1 || bytes[0] == 2) {
            bytes[1..4].fill(0);
        }
        assert_eq!(
            AhbCtrlMsg::decode(&bytes).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    assert_eq!(
        AhbReplyMsg::decode(&[0u8; REPLY_MSG_LEN - 1])
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(
        AhbReplyMsg::decode(&[0u8; REPLY_MSG_LEN + 1])
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    let mut bad_reply_tag = [0u8; REPLY_MSG_LEN];
    bad_reply_tag[0] = 9;
    assert_eq!(
        AhbReplyMsg::decode(&bad_reply_tag).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}
