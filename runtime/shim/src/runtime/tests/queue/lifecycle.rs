use super::*;
use std::sync::mpsc;

#[test]
fn an_unpublished_stamp_is_never_skipped_and_shutdown_joins_the_actual_waiter() {
    if Fixture::child(
        "lifecycle::an_unpublished_stamp_is_never_skipped_and_shutdown_joins_the_actual_waiter",
    ) {
        return;
    }
    for publish in [false, true] {
        let fixture = Fixture::new();
        {
            let queue = fixture.queue().unwrap();
            let input = Fixture::frame(0x8ac7);
            fixture.peer.seed(4, &input);
            let index = fixture.peer.reserve(); // end可见，slot仍是旧stamp。
            let stop = RunControl::default();
            thread::scope(|scope| {
                let worker = scope.spawn(|| {
                    let mut worker = fixture.thread(&queue, 1).unwrap();
                    match worker.wait(&stop).unwrap() {
                        Some(context) => {
                            assert_eq!(context.frame(), &input);
                            context.complete(Stop::Boundary(ExitKind::Syscall)).unwrap();
                            true
                        }
                        None => false,
                    }
                });
                fixture
                    .peer
                    .wait_value(CONTEXT_QUEUE_NUM_SPINNING_THREADS_OFFSET, 1);
                assert_eq!(
                    fixture
                        .peer
                        .word(CONTEXT_QUEUE_START_OFFSET)
                        .load(Ordering::Acquire),
                    index
                );
                assert_eq!(
                    fixture
                        .peer
                        .tc_wide(4, THREAD_CONTEXT_ACKED_TIME_OFFSET)
                        .load(Ordering::Acquire),
                    0
                );
                assert!(!worker.is_finished());
                if publish {
                    fixture.peer.release(index, 4);
                } else {
                    while !worker.is_finished() {
                        queue.wake_for_shutdown(&stop).unwrap();
                        thread::yield_now();
                    }
                }
                assert_eq!(worker.join().unwrap(), publish);
            });
            fixture.peer.counts(0, 0, u32::from(!publish));
            if !publish {
                assert_eq!(
                    fixture
                        .peer
                        .word(CONTEXT_QUEUE_START_OFFSET)
                        .load(Ordering::Acquire),
                    index
                );
            }
        }
        drop(fixture);
    }
    Fixture::complete();
}

#[test]
fn sleeping_workers_wake_only_with_real_tokens_and_stop_without_leaked_active_counts() {
    if Fixture::child(
        "lifecycle::sleeping_workers_wake_only_with_real_tokens_and_stop_without_leaked_active_counts",
    ) {
        return;
    }
    for fast in [false, true] {
        for awake in [0, 1] {
            let fixture = Fixture::new();
            fixture
                .peer
                .word(CONTEXT_QUEUE_FAST_PATH_DISABLED_OFFSET)
                .store(u32::from(!fast), Ordering::Release);
            fixture
                .peer
                .word(CONTEXT_QUEUE_NUM_AWAKE_CONTEXTS_OFFSET)
                .store(awake, Ordering::Release);
            {
                let queue = fixture.queue().unwrap();
                let stop = RunControl::default();
                let (ready_tx, ready_rx) = mpsc::channel();
                thread::scope(|scope| {
                    let worker = scope.spawn(|| {
                        let mut worker = fixture.thread(&queue, 1).unwrap();
                        ready_tx.send(()).unwrap();
                        assert!(worker.wait(&stop).unwrap().is_none());
                    });
                    ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
                    fixture
                        .peer
                        .wait_value(CONTEXT_QUEUE_NUM_ACTIVE_THREADS_OFFSET, 0);
                    fixture
                        .peer
                        .wait_value(CONTEXT_QUEUE_NUM_SPINNING_THREADS_OFFSET, 0);
                    assert_eq!(
                        fixture
                            .peer
                            .word(CONTEXT_QUEUE_NUM_THREADS_TO_WAKEUP_OFFSET)
                            .load(Ordering::Acquire),
                        0
                    );
                    fixture.peer.wait_message(1, SYSMSG__THREAD_STATE_ASLEEP);
                    assert_eq!(
                        fixture
                            .peer
                            .word(CONTEXT_QUEUE_USED_FAST_PATH_OFFSET)
                            .load(Ordering::Acquire),
                        u32::from(fast)
                    );
                    while !worker.is_finished() {
                        queue.wake_for_shutdown(&stop).unwrap();
                        thread::yield_now();
                    }
                    worker.join().unwrap();
                });
                fixture.peer.counts(0, 0, 0);
            }
            drop(fixture);
        }
    }
    Fixture::complete();
}

#[test]
fn an_idle_worker_claims_a_real_context_after_sentry_enqueues_and_kicks() {
    if Fixture::child(
        "lifecycle::an_idle_worker_claims_a_real_context_after_sentry_enqueues_and_kicks",
    ) {
        return;
    }
    let fixture = Fixture::new();
    {
        let queue = fixture.queue().unwrap();
        let stop = RunControl::default();
        let input = Fixture::frame(0x1b84);
        fixture.peer.seed(7, &input);
        let (ready_tx, ready_rx) = mpsc::channel();
        thread::scope(|scope| {
            let worker = scope.spawn(|| {
                let mut worker = fixture.thread(&queue, 1).unwrap();
                ready_tx.send(()).unwrap();
                let context = worker.wait(&stop).unwrap().unwrap();
                assert_eq!(context.frame(), &input);
                fixture.peer.counts(1, 0, 1);
                context.complete(Stop::Boundary(ExitKind::Syscall)).unwrap();
            });
            ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            fixture
                .peer
                .wait_value(CONTEXT_QUEUE_NUM_ACTIVE_THREADS_OFFSET, 0);
            fixture.peer.enqueue(7);
            fixture.peer.kick();
            worker.join().unwrap();
        });
        fixture.peer.counts(0, 0, 0);
    }
    drop(fixture);
    Fixture::complete();
}
