use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use asl_abi_kms::KmsImportExternalAhbReq;
use asl_media::ahb_pool::{
    AhbFrameMeta, AhbLeaseRequest, AhbPoolSender, MockAhbHandle, MockAhbTransport,
};
use asl_media::seqpacket::{create_seqpacket_pair, create_stream_pair};
use rustix::pipe::pipe;

use crate::pixel::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ABGR2101010, DRM_FORMAT_ABGR16161616F, DRM_FORMAT_ARGB8888,
    DRM_FORMAT_NV12, DRM_FORMAT_P010, DRM_FORMAT_XBGR8888,
};

use super::{
    EXTERNAL_AHB_ID_BASE, ImportedAhbStore, ahb_format_to_drm_fourcc, is_external_ahb_handle,
};

fn mock_nv12(tag: u64) -> MockAhbHandle {
    MockAhbHandle::with_format(tag, 1280, 720, 0x23)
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
    let sender = AhbPoolSender::new(
        Arc::new(MockAhbTransport::default()),
        move |p, b, g, fence| {
            let _ = rel_tx.send((p, b, g, fence.is_some()));
        },
    );

    let gl_closed = Arc::new(AtomicUsize::new(0));
    let gl_closed_cb = Arc::clone(&gl_closed);
    let store_slot: Arc<Mutex<Option<Arc<ImportedAhbStore<MockAhbTransport>>>>> =
        Arc::new(Mutex::new(None));
    let store_for_cb = Arc::clone(&store_slot);

    let store = Arc::new(ImportedAhbStore::with_config(
        Arc::new(MockAhbTransport::default()),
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
                handle: mock_nv12(42),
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
    assert_eq!((h.tag, w, height, fourcc), (42, 1280, 720, DRM_FORMAT_NV12));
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
    let sender = AhbPoolSender::new(
        Arc::new(MockAhbTransport::default()),
        move |p, b, g, fence| {
            let _ = rel_tx.send((p, b, g, fence.is_some()));
        },
    );
    let store = ImportedAhbStore::with_config(
        Arc::new(MockAhbTransport::default()),
        Duration::from_millis(500),
        |_| {},
    );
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
                    handle: mock_nv12(tag),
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
    assert_eq!(acq1.handle.tag, 100);

    send_gen(1, 2, 200);
    assert_eq!(
        store
            .import_external_ahb(make_import_req(chan_id, 1, 1, 2, DRM_FORMAT_P010, h), None)
            .expect("update gen 2"),
        h
    );

    let acq2 = store.acquire_lease_meta(h).expect("acq2");
    assert_eq!(acq2.handle.tag, 200);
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

#[test]
fn ahb_format_to_drm_fourcc_maps_known_formats_and_rejects_unknown() {
    assert_eq!(ahb_format_to_drm_fourcc(1), Ok(DRM_FORMAT_ABGR8888));
    assert_eq!(ahb_format_to_drm_fourcc(2), Ok(DRM_FORMAT_XBGR8888));
    assert_eq!(ahb_format_to_drm_fourcc(5), Ok(DRM_FORMAT_ARGB8888));
    assert_eq!(ahb_format_to_drm_fourcc(0x16), Ok(DRM_FORMAT_ABGR16161616F));
    assert_eq!(ahb_format_to_drm_fourcc(0x23), Ok(DRM_FORMAT_NV12));
    assert_eq!(ahb_format_to_drm_fourcc(0x2b), Ok(DRM_FORMAT_ABGR2101010));
    assert_eq!(ahb_format_to_drm_fourcc(0x36), Ok(DRM_FORMAT_P010));

    for unsupported in [0, 3, 4, 0x3231_5659] {
        assert_eq!(ahb_format_to_drm_fourcc(unsupported), Err(unsupported));
    }
}

#[test]
fn attached_gl_rgba_slot_routes_gl_read_fence_to_slot_not_source_lease() {
    let (rel_tx, rel_rx) = mpsc::channel::<(u64, u64, u64, bool)>();
    let sender = AhbPoolSender::new(
        Arc::new(MockAhbTransport::default()),
        move |p, b, g, fence| {
            let _ = rel_tx.send((p, b, g, fence.is_some()));
        },
    );
    let store_slot: Arc<Mutex<Option<Arc<ImportedAhbStore<MockAhbTransport>>>>> =
        Arc::new(Mutex::new(None));
    let store_for_cb = Arc::clone(&store_slot);
    let kept_writers: Arc<Mutex<Vec<OwnedFd>>> = Arc::new(Mutex::new(Vec::new()));
    let writers_for_cb = Arc::clone(&kept_writers);
    let store = Arc::new(ImportedAhbStore::with_config(
        Arc::new(MockAhbTransport::default()),
        Duration::from_millis(500),
        move |handle| {
            let (r, w) = pipe().expect("gl read fence pipe");
            writers_for_cb.lock().unwrap().push(w);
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

    sender
        .lease_to_peer(
            peer_id,
            AhbLeaseRequest {
                pool_id: 9,
                buf_id: 3,
                generation: 1,
                handle: mock_nv12(99),
                meta: AhbFrameMeta::default(),
                acquire_fence: None,
            },
        )
        .expect("lease");
    let handle = store
        .import_external_ahb(make_import_req(chan_id, 9, 3, 1, DRM_FORMAT_NV12, 0), None)
        .expect("import");

    let lease = store.begin_gfxstream_resolve(handle).expect("begin");
    let pool = super::blitter::RgbaBlitPool::<MockAhbHandle>::new(1, 1, 0);
    let acq = pool
        .acquire_slot(1280, 720, |w, h| {
            Ok(MockAhbHandle::with_format(777, w, h, 1))
        })
        .expect("acquire rgba slot");
    assert!(store.attach_gl_rgba_slot(handle, &lease, acq.lease).is_ok());
    drop(lease);

    // Releasing triggers two-phase GL teardown which records a GL read fence via `close_gl`.
    // Because `gl_rgba_slot` is attached, that fence must route to the pooled RGBA slot rather
    // than the source YUV lease (which received its own blitter release fence earlier).
    assert!(store.release(handle, None));
    let (p, b, g, src_has_fence) = rel_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("source lease released");
    assert_eq!((p, b, g, src_has_fence), (9, 3, 1, false));

    // Reacquiring the returned pooled slot observes the unsignaled GL read fence recorded above.
    let reused = pool
        .acquire_slot(1280, 720, |_, _| panic!("should reuse returned slot"))
        .expect("reuse");
    assert_eq!(reused.lease.handle().tag, 777);
    assert!(reused.last_read_fence.is_some());

    *store_slot.lock().unwrap() = None;
}

#[test]
fn rgba_blit_pool_handles_multi_resolution_and_bounds_overflow() {
    use std::sync::atomic::{AtomicU64, Ordering};

    let pool = super::RgbaBlitPool::<u64>::new(2, 4, 1);
    let next_id = AtomicU64::new(1);
    let alloc = |_w: u32, _h: u32| Ok(next_id.fetch_add(1, Ordering::Relaxed));

    let a1 = pool.acquire_slot(1920, 1080, alloc).expect("1080p #1");
    let a2 = pool.acquire_slot(1920, 1080, alloc).expect("1080p #2");
    let b1 = pool.acquire_slot(1280, 720, alloc).expect("720p #1");
    let b2 = pool.acquire_slot(1280, 720, alloc).expect("720p #2");
    assert_eq!(next_id.load(Ordering::Relaxed), 5);

    // Overflow bounded to 1 transient slot when 1080p slots are pinned.
    let ov = pool.acquire_slot(1920, 1080, alloc).expect("overflow");
    assert!(pool.acquire_slot(1920, 1080, alloc).is_err());

    // Dropping overflow retires its handle without polluting the pooled ring.
    let ov_id = *ov.lease.handle();
    drop(ov);
    assert_eq!(pool.take_retired(), vec![ov_id]);

    // Returning both resolutions preserves both in the 4-slot total pool without eviction.
    let a1_id = *a1.lease.handle();
    let b1_id = *b1.lease.handle();
    drop(a1);
    drop(b1);

    let a_reused = pool.acquire_slot(1920, 1080, alloc).expect("reuse 1080p");
    let b_reused = pool.acquire_slot(1280, 720, alloc).expect("reuse 720p");
    assert_eq!(*a_reused.lease.handle(), a1_id);
    assert_eq!(*b_reused.lease.handle(), b1_id);

    drop((a2, b2, a_reused, b_reused));
}

#[test]
fn rgba_blit_pool_prefers_signaled_slot_and_propagates_unsignaled_read_fence() {
    use std::sync::atomic::{AtomicU64, Ordering};

    let pool = super::RgbaBlitPool::<u64>::new(2, 4, 0);
    let next_id = AtomicU64::new(10);
    let alloc = |_w: u32, _h: u32| Ok(next_id.fetch_add(1, Ordering::Relaxed));

    let s1 = pool.acquire_slot(640, 480, alloc).expect("slot 1");
    let s2 = pool.acquire_slot(640, 480, alloc).expect("slot 2");
    let id1 = *s1.lease.handle();
    let id2 = *s2.lease.handle();

    let (unsig_r, _unsig_w) = pipe().expect("unsignaled pipe");
    s1.lease.record_read_fence(unsig_r);
    let (sig_r, sig_w) = pipe().expect("signaled pipe");
    rustix::io::write(&sig_w, &[1u8]).expect("signal");
    s2.lease.record_read_fence(sig_r);

    drop(s1);
    drop(s2);

    // Must pick signaled slot 2 first with `last_read_fence == None`.
    let first = pool.acquire_slot(640, 480, alloc).expect("prefer signaled");
    assert_eq!(*first.lease.handle(), id2);
    assert!(first.last_read_fence.is_none());

    // Next acquisition reuses slot 1 and hands back its unsignaled read fence for GPU wait.
    let second = pool
        .acquire_slot(640, 480, alloc)
        .expect("fallback unsignaled");
    assert_eq!(*second.lease.handle(), id1);
    assert!(second.last_read_fence.is_some());
    assert!(super::is_yuv_fourcc(DRM_FORMAT_NV12));
    assert!(super::is_yuv_fourcc(crate::pixel::DRM_FORMAT_P010));
    assert!(!super::is_yuv_fourcc(crate::pixel::DRM_FORMAT_ABGR8888));
}
