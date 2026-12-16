use super::*;
use std::os::fd::FromRawFd;

fn make_pipe_pair() -> (OwnedFd, OwnedFd) {
    let mut fds = [-1 as libc::c_int; 2];
    // SAFETY: Valid 2-element array for `pipe`.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    // SAFETY: Newly created pipe descriptors.
    unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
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
    let peer_ptr = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            SHARED_PAGE_SIZE,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            carrier_fd.as_raw_fd(),
            0,
        )
    };
    assert_ne!(peer_ptr, libc::MAP_FAILED);
    // SAFETY: First 16 bytes match `SharedSyncPage`.
    let peer_page = unsafe { &*(peer_ptr.cast::<SharedSyncPage>()) };

    let (fence_r, fence_w) = make_pipe_pair();
    timeline.signal_point(3, Some(fence_r));
    assert_eq!(peer_page.materialized_point.load(Ordering::Acquire), 3);
    assert_eq!(peer_page.signaled_point.load(Ordering::Acquire), 0);
    assert!(timeline.export_point_fd(3).expect("export").is_some());

    // Signal the host fence pipe; export observes POLLIN and advances signaled_point.
    let one: u8 = 1;
    // SAFETY: Valid pipe write end.
    assert_eq!(
        unsafe { libc::write(fence_w.as_raw_fd(), (&one as *const u8).cast(), 1) },
        1
    );
    assert!(timeline.export_point_fd(3).expect("export ready").is_none());
    assert_eq!(peer_page.signaled_point.load(Ordering::Acquire), 3);

    // SAFETY: Unmapping `peer_ptr` mapped above.
    unsafe {
        assert_eq!(libc::munmap(peer_ptr, SHARED_PAGE_SIZE), 0);
    }
    reg.remove(id);
    assert!(reg.lookup_id(id).is_none());
}

#[test]
fn out_of_order_timeline_points_preserve_monotonic_signaled_point() {
    let reg = SyncobjRegistry::new();
    let (id, _carrier_fd, _notify_fd) = reg.create(false).expect("create");
    let timeline = reg.lookup_id(id).expect("lookup");

    // Materialize point 2 with an unsignaled fence, then point 5 as already signaled.
    // Querying point 5 must NOT advance signaled_point past the still-pending point 2.
    let (fence_r, fence_w) = make_pipe_pair();
    timeline.signal_point(2, Some(fence_r));
    timeline.signal_point(5, None);
    assert_eq!(timeline.materialized_point(), 5);
    assert_eq!(timeline.signaled_point(), 0);
    assert!(
        timeline
            .export_point_fd(5)
            .expect("point 5 ready")
            .is_none()
    );
    assert_eq!(timeline.signaled_point(), 0);

    // Once point 2's fence signals, signaled_point advances through 5.
    let one: u8 = 1;
    // SAFETY: Valid pipe write end.
    assert_eq!(
        unsafe { libc::write(fence_w.as_raw_fd(), (&one as *const u8).cast(), 1) },
        1
    );
    assert!(
        timeline
            .export_point_fd(2)
            .expect("point 2 ready")
            .is_none()
    );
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
