use super::*;

fn make_pipe_pair() -> (OwnedFd, OwnedFd) {
    rustix::pipe::pipe().expect("pipe")
}

#[test]
fn shared_page_tracks_materialized_and_signaled_points() {
    let reg = SyncobjRegistry::new();
    let (id, carrier_fd, _notify_fd) = reg.create(false).expect("create syncobj");
    let timeline = reg.lookup_id(id).expect("lookup by id");
    assert_eq!(timeline.id(), id);
    assert_eq!(timeline.materialized_point(), 0);
    assert_eq!(timeline.signaled_point(), 0);

    // Map carrier_fd independently just like Sentry does and verify zero-IPC visibility.
    // SAFETY: Valid 4 KiB shared mapping of `carrier_fd`.
    let peer_map = unsafe {
        RawMmap::map_shared(
            carrier_fd.as_fd(),
            SHARED_PAGE_SIZE,
            ProtFlags::READ | ProtFlags::WRITE,
        )
    }
    .expect("mmap carrier_fd");
    // SAFETY: First 16 bytes match `SharedSyncPage`.
    let peer_page = unsafe { &*(peer_map.as_ptr().cast::<SharedSyncPage>()) };

    let (fence_r, fence_w) = make_pipe_pair();
    timeline.signal_point(3, Some(fence_r));
    assert_eq!(peer_page.materialized_point.load(Ordering::Acquire), 3);
    assert_eq!(peer_page.signaled_point.load(Ordering::Acquire), 0);
    assert!(timeline.export_point_fd(3).expect("export").is_some());

    // Signal the host fence pipe; export observes POLLIN and advances signaled_point.
    assert_eq!(rustix::io::write(&fence_w, &[1u8]).expect("write fence"), 1);
    assert!(timeline.export_point_fd(3).expect("export ready").is_none());
    assert_eq!(peer_page.signaled_point.load(Ordering::Acquire), 3);

    drop(peer_map);
    reg.remove(id);
    assert!(reg.lookup_id(id).is_none());
}

#[test]
fn out_of_order_timeline_points_preserve_monotonic_signaled_point() {
    let reg = SyncobjRegistry::new();
    let (id, _carrier_fd, _notify_fd) = reg.create(false).expect("create");
    let timeline = reg.lookup_id(id).expect("lookup");

    // Materialize point 2 with an unsignaled fence, then point 5 as already signaled.
    // Querying point 5 must NOT report signaled or advance signaled_point past the still-pending
    // point 2.
    let (fence_r, fence_w) = make_pipe_pair();
    timeline.signal_point(2, Some(fence_r));
    timeline.signal_point(5, None);
    assert_eq!(timeline.materialized_point(), 5);
    assert_eq!(timeline.signaled_point(), 0);
    assert!(
        timeline
            .export_point_fd(5)
            .expect("point 5 blocked by point 2")
            .is_some()
    );
    assert_eq!(timeline.signaled_point(), 0);

    // Once point 2's fence signals, point 5 becomes signaled and signaled_point advances through 5.
    assert_eq!(rustix::io::write(&fence_w, &[1u8]).expect("write fence"), 1);
    assert!(
        timeline
            .export_point_fd(5)
            .expect("point 5 ready after point 2")
            .is_none()
    );
    assert_eq!(timeline.signaled_point(), 5);
    reg.remove(id);
}

#[test]
fn timeline_point_waits_for_both_earlier_and_target_unsignaled_fences() {
    let reg = SyncobjRegistry::new();
    let (id, _carrier_fd, _notify_fd) = reg.create(false).expect("create");
    let timeline = reg.lookup_id(id).expect("lookup");

    let (r2, w2) = make_pipe_pair();
    let (r5, w5) = make_pipe_pair();
    timeline.signal_point(2, Some(r2));
    timeline.signal_point(5, Some(r5));
    assert!(timeline.export_point_fd(5).expect("blocked").is_some());

    // Point 5 signaling before point 2 must still keep point 5 unsignaled.
    assert_eq!(rustix::io::write(&w5, &[1u8]).expect("write 5"), 1);
    assert!(
        timeline
            .export_point_fd(5)
            .expect("still blocked by 2")
            .is_some()
    );
    assert_eq!(timeline.signaled_point(), 0);

    // Once point 2 also signals, point 5 completes and signaled_point advances to 5.
    assert_eq!(rustix::io::write(&w2, &[1u8]).expect("write 2"), 1);
    assert!(timeline.export_point_fd(5).expect("now ready").is_none());
    assert_eq!(timeline.signaled_point(), 5);
    reg.remove(id);
}

#[test]
fn binary_signal_and_reset() {
    let reg = SyncobjRegistry::new();
    let (id, _carrier_fd, _notify_fd) = reg.create(true).expect("create signaled");
    let timeline = reg.lookup_id(id).expect("lookup");
    assert_eq!(timeline.materialized_point(), 1);
    assert_eq!(timeline.signaled_point(), 1);
    assert!(timeline.export_point_fd(0).expect("export").is_none());

    timeline.reset();
    assert_eq!(timeline.materialized_point(), 0);
    assert_eq!(timeline.signaled_point(), 0);
    assert!(timeline.export_point_fd(0).is_err());

    timeline.signal_point(0, None);
    assert_eq!(timeline.materialized_point(), 1);
    assert_eq!(timeline.signaled_point(), 1);
}
