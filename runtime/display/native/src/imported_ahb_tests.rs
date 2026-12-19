use std::io;
use std::os::fd::{OwnedFd, RawFd};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use asl_abi_kms::KmsImportExternalAhbReq;
use asl_media::ahb_pool::{
    AhbBufferMeta, AhbFrameMeta, AhbLeaseRequest, AhbPoolSender, AhbTransport,
};
use asl_media::seqpacket::{create_seqpacket_pair, create_stream_pair};
use rustix::pipe::pipe;

use crate::pixel::{DRM_FORMAT_NV12, DRM_FORMAT_P010};

use super::{EXTERNAL_AHB_ID_BASE, ImportedAhbStore, is_external_ahb_handle};

#[derive(Clone, Debug, PartialEq, Eq)]
struct MockHandle(u64);

struct MockTransport;

impl AhbTransport for MockTransport {
    type Handle = MockHandle;

    fn describe(&self, _handle: &Self::Handle) -> AhbBufferMeta {
        AhbBufferMeta {
            width: 1280,
            height: 720,
            format: 0x23,
            usage: 0,
        }
    }

    fn send_handle(&self, side_fd: RawFd, handle: &Self::Handle) -> io::Result<()> {
        let bytes = handle.0.to_le_bytes();
        // SAFETY: `side_fd` is an open connected Unix stream socket.
        let rc = unsafe { libc::send(side_fd, bytes.as_ptr().cast(), bytes.len(), 0) };
        if rc == bytes.len() as isize {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn recv_handle(&self, side_fd: RawFd) -> io::Result<Self::Handle> {
        let mut bytes = [0u8; 8];
        let mut off = 0usize;
        while off < bytes.len() {
            // SAFETY: `side_fd` is an open connected Unix stream socket.
            let rc = unsafe {
                libc::recv(
                    side_fd,
                    bytes[off..].as_mut_ptr().cast(),
                    bytes.len() - off,
                    0,
                )
            };
            if rc <= 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof"));
            }
            off += rc as usize;
        }
        Ok(MockHandle(u64::from_le_bytes(bytes)))
    }
}

fn make_pair() -> ((OwnedFd, OwnedFd), (OwnedFd, OwnedFd)) {
    let (ctrl_a, ctrl_b) = create_seqpacket_pair().expect("ctrl pair");
    let (side_a, side_b) = create_stream_pair().expect("side pair");
    ((ctrl_a, side_a), (ctrl_b, side_b))
}

fn make_import_req(
    chan_id: u64,
    pool_id: u64,
    buf_id: u64,
    generation: u64,
    fourcc: u32,
    existing_handle: u32,
) -> KmsImportExternalAhbReq {
    KmsImportExternalAhbReq {
        peer_channel_id: chan_id,
        pool_id,
        buf_id,
        generation,
        width: 1280,
        height: 720,
        fourcc,
        existing_handle,
    }
}

#[test]
fn import_waits_for_delayed_frame_and_preserves_two_phase_gl_teardown() {
    let (rel_tx, rel_rx) = mpsc::channel::<(u64, u64, u64, bool)>();
    let sender = AhbPoolSender::new(Arc::new(MockTransport), move |p, b, g, fence| {
        let _ = rel_tx.send((p, b, g, fence.is_some()));
    });

    let gl_closed = Arc::new(AtomicUsize::new(0));
    let gl_closed_cb = Arc::clone(&gl_closed);
    let store_slot: Arc<Mutex<Option<Arc<ImportedAhbStore<MockTransport>>>>> =
        Arc::new(Mutex::new(None));
    let store_for_cb = Arc::clone(&store_slot);

    let store = Arc::new(ImportedAhbStore::with_config(
        Arc::new(MockTransport),
        Duration::from_millis(500),
        move |handle| {
            gl_closed_cb.fetch_add(1, Ordering::SeqCst);
            let (r, _w) = pipe().expect("fence pipe");
            if let Some(st) = store_for_cb.lock().unwrap().as_ref() {
                st.record_release_fence(handle, r);
            }
        },
    ));
    *store_slot.lock().unwrap() = Some(Arc::clone(&store));

    let ((s_ctrl, s_side), (r_ctrl, r_side)) = make_pair();
    let peer_id = sender.add_peer(s_ctrl, s_side).expect("sender add_peer");
    let chan_id = store
        .attach_producer(r_ctrl, r_side)
        .expect("store attach_producer");

    let store_bg = Arc::clone(&store);
    let import_thread = thread::spawn(move || {
        store_bg.import_external_ahb(make_import_req(chan_id, 7, 11, 1, DRM_FORMAT_NV12, 0), None)
    });

    thread::sleep(Duration::from_millis(25));
    sender
        .lease_to_peer(
            peer_id,
            AhbLeaseRequest {
                pool_id: 7,
                buf_id: 11,
                generation: 1,
                handle: MockHandle(42),
                meta: AhbFrameMeta {
                    crop: [0, 0, 1280, 720],
                    dataspace: 99,
                },
                acquire_fence: None,
            },
        )
        .expect("lease_to_peer");

    let handle = import_thread.join().unwrap().expect("import succeeded");
    assert!(is_external_ahb_handle(handle));
    assert_eq!(handle, EXTERNAL_AHB_ID_BASE);

    let (h, _, w, height, fourcc) = store.resolve_for_gfxstream(handle).expect("resolve");
    assert_eq!(
        (h, w, height, fourcc),
        (MockHandle(42), 1280, 720, DRM_FORMAT_NV12)
    );
    assert!(store.release(handle, None));
    assert_eq!(gl_closed.load(Ordering::SeqCst), 1);

    let (p, b, g, has_fence) = rel_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("release callback");
    assert_eq!((p, b, g, has_fence), (7, 11, 1, true));

    *store_slot.lock().unwrap() = None;
}

#[test]
fn mutable_slot_update_bumps_generation_and_defers_old_release_until_pin_drops() {
    let (rel_tx, rel_rx) = mpsc::channel::<(u64, u64, u64, bool)>();
    let sender = AhbPoolSender::new(Arc::new(MockTransport), move |p, b, g, fence| {
        let _ = rel_tx.send((p, b, g, fence.is_some()));
    });
    let store =
        ImportedAhbStore::with_config(Arc::new(MockTransport), Duration::from_millis(500), |_| {});
    let ((s_ctrl, s_side), (r_ctrl, r_side)) = make_pair();
    let peer_id = sender.add_peer(s_ctrl, s_side).expect("sender add_peer");
    let chan_id = store
        .attach_producer(r_ctrl, r_side)
        .expect("store attach_producer");

    let send_gen = |buf_id: u64, generation: u64, tag: u64| {
        sender
            .lease_to_peer(
                peer_id,
                AhbLeaseRequest {
                    pool_id: 1,
                    buf_id,
                    generation,
                    handle: MockHandle(tag),
                    meta: AhbFrameMeta::default(),
                    acquire_fence: None,
                },
            )
            .expect("lease");
    };

    send_gen(0, 1, 100);
    let h = store
        .import_external_ahb(make_import_req(chan_id, 1, 0, 1, DRM_FORMAT_NV12, 0), None)
        .expect("import gen 1");
    assert_eq!(
        store
            .import_external_ahb(make_import_req(chan_id, 1, 0, 1, DRM_FORMAT_NV12, h), None)
            .expect("idempotent re-import"),
        h
    );

    let acq1 = store.acquire_lease_meta(h).expect("acq1");
    assert_eq!(acq1.handle, MockHandle(100));

    send_gen(1, 2, 200);
    assert_eq!(
        store
            .import_external_ahb(make_import_req(chan_id, 1, 1, 2, DRM_FORMAT_P010, h), None)
            .expect("update gen 2"),
        h
    );

    let acq2 = store.acquire_lease_meta(h).expect("acq2");
    assert_eq!(acq2.handle, MockHandle(200));
    assert!(acq2.display_generation > acq1.display_generation);
    assert!(rel_rx.recv_timeout(Duration::from_millis(50)).is_err());

    let (r, _w) = pipe().expect("rel pipe");
    acq1.pin.record_release_fence(r);
    drop(acq1);
    assert_eq!(
        rel_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("gen 1 released"),
        (1, 0, 1, true)
    );

    assert!(store.release(h, None));
    drop(acq2);
    assert_eq!(
        rel_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("gen 2 released"),
        (1, 1, 2, false)
    );
}
