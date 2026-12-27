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
fn duplicate_release_is_ignored_and_retired_entries_share_lru_cap() {
    use super::wire::{AhbCtrlMsg, MAX_CTRL_MSG_LEN};
    use crate::seqpacket::send_seqpacket_timeout;
    use std::os::fd::AsFd;

    let transport = Arc::new(MockTransport::default());
    let (frm_tx, frm_rx) = mpsc::channel::<ReceivedAhbFrame<MockAhb>>();
    let receiver = AhbPoolReceiver::with_config(
        Arc::clone(&transport),
        Duration::from_millis(500),
        2,
        move |f| {
            let _ = frm_tx.send(f);
        },
        |_, _, _| {},
    );
    let (ctrl_s, ctrl_r) = create_seqpacket_pair().expect("ctrl");
    let (side_s, side_r) = create_stream_pair().expect("side");
    let ch_id = receiver.add_peer(ctrl_r, side_r).expect("add peer");

    // Register buf 1 (reg_seq=1) and take lease gen=1.
    let hdr = |buf_id: u64, reg_seq: u64| AhbSideHeader {
        magic: AHB_SIDE_MAGIC,
        pool_id: 1,
        buf_id,
        reg_seq,
        width: 64,
        height: 64,
        format: 1,
        usage: 0,
    };
    write_exact_raw(side_s.as_raw_fd(), &hdr(1, 1).encode()).expect("hdr 1.1");
    transport
        .send_handle(side_s.as_raw_fd(), &MockAhb::new(11, 64, 64))
        .expect("h11");
    let mut wire = [0u8; MAX_CTRL_MSG_LEN];
    let n1 = AhbCtrlMsg::Frame {
        pool_id: 1,
        buf_id: 1,
        reg_seq: 1,
        generation: 1,
        crop: [0, 0, 64, 64],
        dataspace: 0,
        has_acquire_fence: false,
    }
    .encode(&mut wire);
    send_seqpacket_timeout(ctrl_s.as_fd(), &wire[..n1], &[], Duration::from_secs(2))
        .expect("frame 1");
    let _ = frm_rx.recv_timeout(Duration::from_secs(2)).expect("recv 1");
    assert_eq!(receiver.in_flight_leases(ch_id, 1, 1), 1);

    // Re-register buf 1 (reg_seq=2) and lease gen=2; duplicate release of gen=1 must not drop gen=2.
    write_exact_raw(side_s.as_raw_fd(), &hdr(1, 2).encode()).expect("hdr 1.2");
    transport
        .send_handle(side_s.as_raw_fd(), &MockAhb::new(12, 64, 64))
        .expect("h12");
    assert!(wait_until(Duration::from_secs(2), || {
        receiver
            .get_imported(ch_id, 1, 1)
            .is_some_and(|(h, _)| h.tag == 12)
    }));
    let n2 = AhbCtrlMsg::Frame {
        pool_id: 1,
        buf_id: 1,
        reg_seq: 2,
        generation: 2,
        crop: [0, 0, 64, 64],
        dataspace: 0,
        has_acquire_fence: false,
    }
    .encode(&mut wire);
    send_seqpacket_timeout(ctrl_s.as_fd(), &wire[..n2], &[], Duration::from_secs(2))
        .expect("frame 2");
    let _ = frm_rx.recv_timeout(Duration::from_secs(2)).expect("recv 2");
    assert_eq!(receiver.in_flight_leases(ch_id, 1, 1), 2);

    receiver
        .release_lease(ch_id, 1, 1, 1, None)
        .expect("release gen 1");
    receiver
        .release_lease(ch_id, 1, 1, 1, None)
        .expect("dup release gen 1");
    assert_eq!(receiver.in_flight_leases(ch_id, 1, 1), 1);

    receiver
        .release_lease(ch_id, 1, 1, 2, None)
        .expect("release gen 2");
    assert_eq!(receiver.in_flight_leases(ch_id, 1, 1), 0);

    // Repeated re-registrations without Unregister stay bounded by max_imported_per_peer (=2).
    for reg_seq in 3..=10u64 {
        write_exact_raw(side_s.as_raw_fd(), &hdr(1, reg_seq).encode()).expect("hdr churn");
        transport
            .send_handle(side_s.as_raw_fd(), &MockAhb::new(reg_seq, 64, 64))
            .expect("h churn");
        assert!(wait_until(Duration::from_secs(2), || {
            receiver
                .get_imported(ch_id, 1, 1)
                .is_some_and(|(h, _)| h.tag == reg_seq)
        }));
        assert!(receiver.total_cached_count(ch_id) <= 2);
    }
    assert!(receiver.has_peer(ch_id));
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
