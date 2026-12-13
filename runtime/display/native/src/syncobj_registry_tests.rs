use super::*;
use std::os::fd::FromRawFd;
use std::sync::mpsc;
use std::time::Duration;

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
    let timeline = reg.lookup_fd(carrier_fd.as_fd()).expect("lookup by fd");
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

    // Signal the host fence pipe and mark signaled.
    let one: u8 = 1;
    // SAFETY: Valid pipe write end.
    assert_eq!(
        unsafe { libc::write(fence_w.as_raw_fd(), (&one as *const u8).cast(), 1) },
        1
    );
    timeline.mark_point_signaled(3);
    assert_eq!(peer_page.signaled_point.load(Ordering::Acquire), 3);

    // SAFETY: Unmapping `peer_ptr` mapped above.
    unsafe {
        assert_eq!(libc::munmap(peer_ptr, SHARED_PAGE_SIZE), 0);
    }
    reg.remove(id);
    assert!(reg.lookup_id(id).is_none());
    assert!(reg.lookup_fd(carrier_fd.as_fd()).is_none());
}

#[test]
fn out_of_order_materialization_wakes_waiter() {
    let reg = SyncobjRegistry::new();
    let (id, carrier_fd, _notify_fd) = reg.create(false).expect("create");
    let timeline = reg.lookup_fd(carrier_fd.as_fd()).expect("lookup");

    let (tx, rx) = mpsc::channel();
    let sub = timeline.take_or_subscribe_point(5, move |fd| {
        let _ = tx.send(fd.is_some());
    });
    assert!(sub.is_err());

    let (fence_r, fence_w) = make_pipe_pair();
    timeline.signal_point(5, Some(fence_r));
    let got_fence = rx
        .recv_timeout(Duration::from_secs(1))
        .expect("waiter must fire on materialization");
    assert!(got_fence);

    // Once the fence becomes readable, immediate query sees signaled state.
    let one: u8 = 1;
    // SAFETY: Valid pipe write end.
    assert_eq!(
        unsafe { libc::write(fence_w.as_raw_fd(), (&one as *const u8).cast(), 1) },
        1
    );
    let ready = timeline
        .take_or_subscribe_point(5, |_| panic!("already ready"))
        .expect("must be ready");
    assert!(ready.is_none());
    assert_eq!(timeline.signaled_point(), 5);
    reg.remove(id);
}

#[test]
fn binary_signal_and_reset() {
    let reg = SyncobjRegistry::new();
    let (_id, carrier_fd, _notify_fd) = reg.create(true).expect("create signaled");
    let timeline = reg.lookup_fd(carrier_fd.as_fd()).expect("lookup");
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
