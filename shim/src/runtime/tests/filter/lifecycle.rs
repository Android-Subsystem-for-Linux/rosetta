use super::*;

#[test]
fn kernel_filter_is_installed_before_ready_and_does_not_spread_to_control_threads() {
    if Fixture::child(
        "lifecycle::kernel_filter_is_installed_before_ready_and_does_not_spread_to_control_threads",
    ) {
        return;
    }
    let fixture = Fixture::new();
    Call::zero_write().success(0);
    // 零iov在原生条件下确实0，避免把跨进程读权限EPERM冒充本策略。
    Call::zero_read(fixture.process).success(0);
    let (auxiliary_ready_tx, auxiliary_ready_rx) = mpsc::channel();
    let (check_tx, check_rx) = mpsc::channel();
    let (ready_tx, ready_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    thread::scope(|scope| {
        let auxiliary = scope.spawn(move || {
            Call::zero_write().success(0);
            auxiliary_ready_tx.send(()).unwrap();
            check_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            Call::zero_write().success(0);
            thread::Builder::new()
                .name("filter-helper".to_owned())
                .spawn(|| Call::zero_write().success(0))
                .unwrap()
                .join()
                .unwrap();
        });
        auxiliary_ready_rx
            .recv_timeout(Duration::from_secs(3))
            .unwrap();
        let peer_process = fixture.process;
        let worker = thread::Builder::new().name("a64-exec-filter".to_owned())
            .spawn_scoped(scope, move || {
                execution_filter::install().unwrap(); // 本真实原生线程只安装这一次。
                let tid = Call::tid();
                ready_tx.send(tid).unwrap(); // 安装失败不会走到TID发布。
                release_rx.recv_timeout(Duration::from_secs(3)).unwrap();
                Call::denied_paths();
                Call::self_copy();
                Call::zero_read(peer_process).denied();
                Call::signal_zero(Call::process(), tid).success(0);
                Call::signal_zero(peer_process, peer_process).denied();
                Call::ordinary_paths();
                eprintln!("thread-filter native worker tid={tid} self={} cross={peer_process}; deny/self-readv/futex/clock/getpid PASS", Call::process());
            }).unwrap();
        let tid = ready_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(tid > 0);
        Call::zero_write().success(0);
        Call::zero_read(fixture.process).success(0);
        Call::signal_zero(fixture.process, fixture.process).success(0);
        thread::Builder::new()
            .name("filter-control".to_owned())
            .spawn(|| Call::zero_write().success(0))
            .unwrap()
            .join()
            .unwrap();
        check_tx.send(()).unwrap();
        auxiliary.join().unwrap();
        release_tx.send(()).unwrap();
        worker.join().unwrap();
        Call::zero_write().success(0);
    });
    // actual child waitpid occurs before the special success exit.
    drop(fixture);
    Fixture::complete();
}
