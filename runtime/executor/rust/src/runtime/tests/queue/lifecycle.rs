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
            let index = fixture.peer.reserve(); // Tail 可见，Ring 槽仍是旧 stamp。
            let control = RunControl::default();
            thread::scope(|scope| {
                let worker = scope.spawn(|| {
                    let mut worker = fixture.thread(&queue, 1);
                    match worker.wait(&control).unwrap() {
                        Some(context) => {
                            assert_eq!(context.frame(), &input);
                            context
                                .complete(Stop::Boundary(ExitKind::Syscall), &control)
                                .unwrap();
                            true
                        }
                        None => false,
                    }
                });
                fixture
                    .peer
                    .wait_value(DISPATCH_QUEUE_HEAD_OFFSET, index.wrapping_add(1));
                assert_eq!(
                    fixture
                        .peer
                        .tc_word(4, CONTEXT_SLOT_OWNER_TID_OFFSET)
                        .load(Ordering::Acquire),
                    INVALID_THREAD_ID
                );
                assert!(!worker.is_finished());
                if publish {
                    fixture.peer.release(index, 4);
                } else {
                    control.request_stop().unwrap();
                    queue.wake_for_shutdown().unwrap();
                }
                assert_eq!(worker.join().unwrap(), publish);
            });
            assert_eq!(
                fixture
                    .peer
                    .word(DISPATCH_QUEUE_SLEEPING_THREADS_OFFSET)
                    .load(Ordering::Acquire),
                0
            );
        }
        drop(fixture);
    }
    Fixture::complete();
}

#[test]
fn sleeping_workers_wake_and_stop_without_leaked_sleeping_count() {
    if Fixture::child("lifecycle::sleeping_workers_wake_and_stop_without_leaked_sleeping_count") {
        return;
    }
    let fixture = Fixture::new();
    {
        let queue = fixture.queue().unwrap();
        let control = RunControl::default();
        let (ready_tx, ready_rx) = mpsc::channel();
        thread::scope(|scope| {
            let worker = scope.spawn(|| {
                let mut worker = fixture.thread(&queue, 1);
                ready_tx.send(()).unwrap();
                assert!(worker.wait(&control).unwrap().is_none());
            });
            ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            fixture
                .peer
                .wait_value(DISPATCH_QUEUE_SLEEPING_THREADS_OFFSET, 1);
            control.request_stop().unwrap();
            while !worker.is_finished() {
                queue.wake_for_shutdown().unwrap();
                thread::yield_now();
            }
            worker.join().unwrap();
        });
        assert_eq!(
            fixture
                .peer
                .word(DISPATCH_QUEUE_SLEEPING_THREADS_OFFSET)
                .load(Ordering::Acquire),
            0
        );
    }
    drop(fixture);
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
        let control = RunControl::default();
        let input = Fixture::frame(0x1b84);
        fixture.peer.seed(7, &input);
        let (ready_tx, ready_rx) = mpsc::channel();
        thread::scope(|scope| {
            let worker = scope.spawn(|| {
                let mut worker = fixture.thread(&queue, 1);
                ready_tx.send(()).unwrap();
                let context = worker.wait(&control).unwrap().unwrap();
                assert_eq!(context.frame(), &input);
                assert_eq!(
                    fixture
                        .peer
                        .word(DISPATCH_QUEUE_SLEEPING_THREADS_OFFSET)
                        .load(Ordering::Acquire),
                    0
                );
                context
                    .complete(Stop::Boundary(ExitKind::Syscall), &control)
                    .unwrap();
            });
            ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            fixture
                .peer
                .wait_value(DISPATCH_QUEUE_SLEEPING_THREADS_OFFSET, 1);
            fixture.peer.enqueue(7);
            fixture.peer.kick();
            worker.join().unwrap();
        });
        assert_eq!(
            fixture
                .peer
                .word(DISPATCH_QUEUE_SLEEPING_THREADS_OFFSET)
                .load(Ordering::Acquire),
            0
        );
    }
    drop(fixture);
    Fixture::complete();
}
