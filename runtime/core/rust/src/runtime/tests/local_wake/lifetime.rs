use super::*;

#[test]
fn unblocked_birth_is_rejected_without_publishing_fds_or_leaving_tls_registered() {
    if Fixture::child(
        "lifetime::unblocked_birth_is_rejected_without_publishing_fds_or_leaving_tls_registered",
    ) {
        return;
    }
    let fixture = Fixture::new();
    Fixture::warm();
    let before = Fixture::descriptors();
    Fixture::set_blocked(libc::SIGCHLD, false);
    let error = ExecutionThread::new_with_wake()
        .err()
        .expect("unblocked SIGCHLD must reject the owned-thread constructor");
    assert_eq!(error.raw_os_error(), Some(libc::EINVAL));
    assert!(!Fixture::blocked(libc::SIGCHLD));
    assert_eq!(Fixture::descriptors(), before);
    let plain = ExecutionThread::new().unwrap();
    drop(plain);
    assert!(!Fixture::blocked(libc::SIGCHLD));
    assert_eq!(Fixture::descriptors(), before);
    Fixture::assert_callbacks(0, 0);
    eprintln!("local-wake unblocked birth=EINVAL; no FDs/TLS remained; original mask retained");
    drop(fixture);
    Fixture::complete();
}

#[test]
fn closing_the_writer_delivers_sticky_eof_and_prevents_guest_reentry() {
    if Fixture::child("lifetime::closing_the_writer_delivers_sticky_eof_and_prevents_guest_reentry")
    {
        return;
    }
    let fixture = Fixture::new();
    Fixture::warm();
    let before = Fixture::descriptors();
    let finite = executable(Isa::A64, &0xd503_201fu32.to_le_bytes());
    let (ready, receive) = mpsc::sync_channel(0);
    let worker = thread::spawn(move || {
        Fixture::set_blocked(libc::SIGCHLD, true);
        let (mut execution, wake) = ExecutionThread::new_with_wake().unwrap();
        assert!(!execution.acknowledge_interrupt().unwrap());
        ready.send(wake).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match execution.acknowledge_interrupt() {
                Ok(_) => {
                    assert!(Instant::now() < deadline, "local EOF was not delivered");
                    thread::yield_now();
                }
                Err(error) => {
                    assert_eq!(error.raw_os_error(), Some(libc::EPIPE));
                    break;
                }
            }
        }
        for _ in 0..3 {
            assert_eq!(
                execution
                    .acknowledge_interrupt()
                    .unwrap_err()
                    .raw_os_error(),
                Some(libc::EPIPE)
            );
        }
        let mut state = frame(Isa::A64);
        let error = unsafe { execution.run(&finite, &mut state, 0) }.unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::EPIPE));
        drop(execution);
        assert!(Fixture::blocked(libc::SIGCHLD));
    });
    drop(receive.recv_timeout(Duration::from_secs(3)).unwrap());
    worker.join().unwrap();
    assert_eq!(Fixture::descriptors(), before);
    Fixture::assert_callbacks(0, 0);
    eprintln!(
        "local-wake final writer close -> sticky EPIPE for ack/run; receiver joined and FDs released"
    );
    drop(fixture);
    Fixture::complete();
}

#[test]
fn notifications_after_reader_join_return_epipe_without_sigpipe_and_release_the_last_fd() {
    if Fixture::child(
        "lifetime::notifications_after_reader_join_return_epipe_without_sigpipe_and_release_the_last_fd",
    ) {
        return;
    }
    let fixture = Fixture::new();
    Fixture::warm();
    let before = Fixture::descriptors();
    let (ready, receive) = mpsc::sync_channel(0);
    let worker = thread::spawn(move || {
        Fixture::set_blocked(libc::SIGCHLD, true);
        let (execution, wake) = ExecutionThread::new_with_wake().unwrap();
        ready.send(wake).unwrap();
        drop(execution);
        assert!(Fixture::blocked(libc::SIGCHLD));
    });
    let wake = receive.recv_timeout(Duration::from_secs(3)).unwrap();
    worker.join().unwrap();
    assert!(!Fixture::blocked(libc::SIGPIPE));
    assert_eq!(Fixture::descriptors().len(), before.len() + 1);
    for _ in 0..128 {
        assert_eq!(wake.notify().unwrap_err().raw_os_error(), Some(libc::EPIPE));
    }
    Fixture::assert_callbacks(0, 0);
    drop(wake);
    assert_eq!(Fixture::descriptors(), before);
    eprintln!(
        "local-wake reader actually joined; 128 late sends=EPIPE with SIGPIPE unblocked; final FD released"
    );
    drop(fixture);
    Fixture::complete();
}
