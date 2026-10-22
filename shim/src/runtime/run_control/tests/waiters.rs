use super::*;

#[test]
fn resume_and_stop_wake_paused_threads_without_restarting_after_stop() {
    if Fixture::child("waiters::resume_and_stop_wake_paused_threads_without_restarting_after_stop")
    {
        return;
    }
    for stop in [false, true] {
        for _ in 0..8 {
            let control = RunControl::default();
            let suspension = control.suspend(|| Ok(())).unwrap();
            thread::scope(|scope| {
                let (started_tx, started_rx) = mpsc::channel();
                let (entered_tx, entered_rx) = mpsc::channel();
                let mut workers = Vec::new();
                for _ in 0..4 {
                    let started = started_tx.clone();
                    let entered = entered_tx.clone();
                    let control = &control;
                    workers.push(scope.spawn(move || {
                        started.send(()).unwrap();
                        let permit = control.enter().unwrap();
                        entered.send(permit.is_some()).unwrap();
                    }));
                }
                for _ in 0..4 {
                    started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
                }
                assert!(matches!(
                    entered_rx.try_recv(),
                    Err(mpsc::TryRecvError::Empty)
                ));
                if stop {
                    control.request_stop().unwrap();
                    // STOP 必须在 editor 仍持有独占许可时直接解除暂停等待。
                    for _ in 0..4 {
                        assert!(!entered_rx.recv_timeout(Duration::from_secs(2)).unwrap());
                    }
                    suspension.resume().unwrap();
                    assert_eq!(control.word().load(Ordering::Acquire), STOP);
                } else {
                    suspension.resume().unwrap();
                    for _ in 0..4 {
                        assert!(entered_rx.recv_timeout(Duration::from_secs(2)).unwrap());
                    }
                }
                for worker in workers {
                    worker.join().unwrap();
                }
            });
            assert_eq!(control.is_stopping(), stop);
            if stop {
                assert!(control.enter().unwrap().is_none());
            } else {
                drop(control.enter().unwrap().unwrap());
            }
        }
    }
    Fixture::complete();
}
