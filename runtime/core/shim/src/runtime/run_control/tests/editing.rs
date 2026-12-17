use super::*;

#[test]
fn pause_is_published_before_notification_and_edits_wait_for_execution_permits() {
    if Fixture::child(
        "editing::pause_is_published_before_notification_and_edits_wait_for_execution_permits",
    ) {
        return;
    }
    let control = RunControl::default();
    let permit = control.enter().unwrap().unwrap();
    thread::scope(|scope| {
        let (notice_tx, notice_rx) = mpsc::channel();
        let (editing_tx, editing_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let worker_control = &control;
        let editor = scope.spawn(move || {
            let suspension = worker_control
                .suspend(|| {
                    assert!(worker_control.is_paused_or_stopping());
                    notice_tx.send(()).unwrap();
                    Ok(())
                })
                .unwrap();
            editing_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            suspension.resume().unwrap();
        });
        notice_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(
            editing_rx.recv_timeout(Duration::from_millis(20)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        drop(permit);
        editing_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(control.is_paused_or_stopping());
        let (entered_tx, entered_rx) = mpsc::channel();
        let waiter = scope.spawn(move || {
            let permit = worker_control.enter().unwrap().unwrap();
            entered_tx.send(()).unwrap();
            drop(permit);
        });
        assert!(matches!(
            entered_rx.recv_timeout(Duration::from_millis(20)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        release_tx.send(()).unwrap();
        editor.join().unwrap();
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        waiter.join().unwrap();
    });
    assert!(!control.is_paused_or_stopping());
    drop(control.enter().unwrap().unwrap());
    Fixture::complete();
}

#[test]
fn separate_mapping_edits_never_overlap_and_drop_resumes_waiters() {
    if Fixture::child("editing::separate_mapping_edits_never_overlap_and_drop_resumes_waiters") {
        return;
    }
    let control = RunControl::default();
    let first = control.suspend(|| Ok(())).unwrap();
    thread::scope(|scope| {
        let (attempt_tx, attempt_rx) = mpsc::channel();
        let (notice_tx, notice_rx) = mpsc::channel();
        let worker_control = &control;
        let editor = scope.spawn(move || {
            attempt_tx.send(()).unwrap();
            let second = worker_control
                .suspend(|| {
                    notice_tx.send(()).unwrap();
                    Ok(())
                })
                .unwrap();
            assert!(worker_control.is_paused_or_stopping());
            drop(second);
        });
        attempt_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(
            notice_rx.recv_timeout(Duration::from_millis(20)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        first.resume().unwrap();
        notice_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        editor.join().unwrap();
    });
    assert!(!control.is_paused_or_stopping());
    drop(control.enter().unwrap().unwrap());
    Fixture::complete();
}

#[test]
fn nested_permits_on_same_thread_block_suspend_until_all_dropped() {
    if Fixture::child("editing::nested_permits_on_same_thread_block_suspend_until_all_dropped") {
        return;
    }
    let control = RunControl::default();
    let first = control.enter().unwrap().unwrap();
    let second = control.try_enter().unwrap();
    thread::scope(|scope| {
        let (notice_tx, notice_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let worker_control = &control;
        let editor = scope.spawn(move || {
            let suspension = worker_control
                .suspend(|| {
                    notice_tx.send(()).unwrap();
                    Ok(())
                })
                .unwrap();
            done_tx.send(()).unwrap();
            suspension.resume().unwrap();
        });
        notice_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(second);
        assert!(matches!(
            done_rx.recv_timeout(Duration::from_millis(20)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        drop(first);
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        editor.join().unwrap();
    });
    assert!(!control.is_paused_or_stopping());
    Fixture::complete();
}

#[test]
fn concurrent_readers_and_suspensions_never_overlap() {
    if Fixture::child("editing::concurrent_readers_and_suspensions_never_overlap") {
        return;
    }
    let control = RunControl::default();
    let active_readers = AtomicU32::new(0);
    let suspended = AtomicU32::new(0);
    let done = AtomicU32::new(0);
    thread::scope(|scope| {
        let mut readers = Vec::new();
        for index in 0..4usize {
            let control = &control;
            let active_readers = &active_readers;
            let suspended = &suspended;
            let done = &done;
            readers.push(scope.spawn(move || {
                let mut iter = 0u32;
                while done.load(Ordering::Acquire) == 0 {
                    let permit = if (iter + index as u32).is_multiple_of(2) {
                        control.try_enter()
                    } else {
                        control.enter().unwrap()
                    };
                    if let Some(permit) = permit {
                        active_readers.fetch_add(1, Ordering::SeqCst);
                        assert_eq!(suspended.load(Ordering::SeqCst), 0);
                        thread::yield_now();
                        active_readers.fetch_sub(1, Ordering::SeqCst);
                        drop(permit);
                    }
                    iter = iter.wrapping_add(1);
                }
            }));
        }
        for _ in 0..64 {
            let suspension = control.suspend(|| Ok(())).unwrap();
            suspended.store(1, Ordering::SeqCst);
            assert_eq!(active_readers.load(Ordering::SeqCst), 0);
            thread::yield_now();
            assert_eq!(active_readers.load(Ordering::SeqCst), 0);
            suspended.store(0, Ordering::SeqCst);
            suspension.resume().unwrap();
        }
        done.store(1, Ordering::Release);
        for reader in readers {
            reader.join().unwrap();
        }
    });
    Fixture::complete();
}

#[test]
fn transient_threads_recycle_reader_slots_past_pool_capacity() {
    if Fixture::child("editing::transient_threads_recycle_reader_slots_past_pool_capacity") {
        return;
    }
    let control = RunControl::default();
    for _ in 0..SLOT_COUNT + 32 {
        thread::scope(|scope| {
            let control = &control;
            scope
                .spawn(move || {
                    let permit = control.enter().unwrap().unwrap();
                    drop(permit);
                })
                .join()
                .unwrap();
        });
    }
    let suspension = control.suspend(|| Ok(())).unwrap();
    suspension.resume().unwrap();
    Fixture::complete();
}
