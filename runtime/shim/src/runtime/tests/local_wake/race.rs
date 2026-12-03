use super::*;
use std::sync::atomic::AtomicUsize;

#[test]
fn sending_during_detach_and_the_live_exit_tail_never_calls_the_old_handler() {
    if Fixture::child(
        "race::sending_during_detach_and_the_live_exit_tail_never_calls_the_old_handler",
    ) {
        return;
    }
    let fixture = Fixture::new();
    Fixture::warm();
    let before = Fixture::descriptors();
    let code = executable(Isa::A64, &0xd503_201fu32.to_le_bytes());
    let mut total_sent = 0;
    for iteration in 0..16 {
        let (ready, receive) = mpsc::sync_channel(0);
        let (retire, retiring) = mpsc::sync_channel(0);
        let (detached, detached_receive) = mpsc::sync_channel(0);
        let (exit, exiting) = mpsc::sync_channel(0);
        let code = Arc::clone(&code);
        let worker = thread::spawn(move || {
            Fixture::set_blocked(libc::SIGCHLD, true);
            let (mut execution, wake) = ExecutionThread::new_with_wake().unwrap();
            ready.send(wake).unwrap();
            retiring.recv().unwrap();
            let mut state = frame(Isa::A64);
            // SAFETY: NOP片段无guest访存；真实并发通知可以在入场前或执行中退出。
            let stop = unsafe { execution.run(&code, &mut state, 0) }.unwrap();
            assert!(matches!(
                stop,
                Stop::Interrupted | Stop::Boundary(ExitKind::Fallthrough)
            ));
            drop(execution);
            assert!(Fixture::blocked(libc::SIGCHLD));
            detached.send(()).unwrap();
            // TLS/reader 已退役，原内核线程仍活着；控制端继续真实发送。
            // 不靠 pthread_exit 更晚才屏蔽信号来掩盖这个尾窗。
            exiting.recv().unwrap();
            assert!(Fixture::blocked(libc::SIGCHLD));
        });
        let wake = Arc::new(receive.recv_timeout(Duration::from_secs(3)).unwrap());
        let _local = Fixture::local_reader(&before);
        let sending = Arc::clone(&wake);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let sent = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&sent);
        let notifier = thread::spawn(move || {
            while !stopped.load(Ordering::Acquire) {
                match sending.notify() {
                    Ok(()) => {
                        observed.fetch_add(1, Ordering::Release);
                    }
                    Err(error) => assert!(
                        matches!(
                            error.raw_os_error(),
                            Some(libc::EAGAIN | libc::EINTR | libc::EPIPE | libc::ECONNRESET)
                        ),
                        "unexpected race send error: {error}"
                    ),
                }
                thread::yield_now();
            }
        });
        let deadline = Instant::now() + Duration::from_secs(3);
        while sent.load(Ordering::Acquire) == 0 {
            assert!(
                Instant::now() < deadline,
                "notifier never sent before detach"
            );
            thread::yield_now();
        }
        retire.send(()).unwrap();
        detached_receive
            .recv_timeout(Duration::from_secs(3))
            .unwrap();
        assert!(
            !worker.is_finished(),
            "exit-tail gate must still hold the real thread"
        );
        // 并发发送者可能尚未取走关闭时的一次 ECONNRESET；之后只能是 EPIPE。
        let first = wake.notify().unwrap_err().raw_os_error();
        assert!(matches!(first, Some(libc::EPIPE | libc::ECONNRESET)));
        for _ in 0..64 {
            assert_eq!(wake.notify().unwrap_err().raw_os_error(), Some(libc::EPIPE));
        }
        Fixture::assert_callbacks(0, 0);
        exit.send(()).unwrap();
        worker.join().unwrap();
        stop.store(true, Ordering::Release);
        notifier.join().unwrap();
        total_sent += sent.load(Ordering::Acquire);
        drop(wake);
        assert_eq!(
            Fixture::descriptors(),
            before,
            "iteration {iteration} leaked an FD"
        );
        Fixture::assert_callbacks(0, 0);
    }
    assert!(total_sent >= 16);
    eprintln!(
        "local-wake detach race: iterations=16 sent={total_sent}; 1024 EPIPE sends while original threads still alive; callbacks/SIGPIPE=0; actual joins and FD equality"
    );
    drop(fixture);
    Fixture::complete();
}
