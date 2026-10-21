use super::*;

#[test]
fn disabled_stack_and_duplicate_registration_preserve_the_real_owner() {
    if Fixture::child(
        "lifecycle::disabled_stack_and_duplicate_registration_preserve_the_real_owner",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let disabled = Snapshot::disable();
    {
        let mut owner = ExecutionThread::new().unwrap();
        let installed = Snapshot::query();
        installed.assert_guarded();
        assert!(ExecutionThread::new().is_err());
        assert_eq!(Snapshot::query(), installed);
        assert!(ExecutionThread::new().is_err());
        assert_eq!(Snapshot::query(), installed);
        // 真正进入原 owner 的 fault 恢复路径，避免只查栈而漏掉 TLS 被误清。
        let code = Fixture::trapping_code();
        let mut frame = super::super::frame(Isa::A64);
        let before = frame.clone();
        let Stop::Fault(fault) = (unsafe { owner.run(&code, &mut frame, 0) }).unwrap() else {
            panic!("original registered owner must still recover its native BRK")
        };
        assert_eq!(fault.signal(), libc::SIGTRAP);
        assert_eq!(frame.gpr, before.gpr);
        assert_eq!(frame.q, before.q);
        assert_eq!(frame.pc, 0x1000);
        assert_eq!(Snapshot::query(), installed);
    }
    assert_eq!(Snapshot::query(), disabled);
    drop(fixture);
    Fixture::complete();
}

#[test]
fn replacing_a_foreign_stack_restores_its_base_size_flags_and_mapping() {
    if Fixture::child(
        "lifecycle::replacing_a_foreign_stack_restores_its_base_size_flags_and_mapping",
    ) {
        return;
    }
    let mut fixture = Fixture::new();
    let foreign = fixture.foreign();
    {
        let _owner = ExecutionThread::new().unwrap();
        let installed = Snapshot::query();
        installed.assert_guarded();
        assert_ne!(installed.base, foreign.base);
        assert!(!installed.contains(foreign.base));
        fixture.assert_foreign_untouched();
    }
    assert_eq!(Snapshot::query(), foreign);
    fixture.assert_foreign_untouched();
    drop(fixture);
    Fixture::complete();
}

#[test]
fn concurrent_threads_own_disjoint_guarded_stacks_and_restore_their_own_prior_state() {
    if Fixture::child(
        "lifecycle::concurrent_threads_own_disjoint_guarded_stacks_and_restore_their_own_prior_state",
    ) {
        return;
    }
    let original = Snapshot::query();
    let barrier = std::sync::Barrier::new(5);
    let (tx, rx) = std::sync::mpsc::channel();
    thread::scope(|scope| {
        let mut workers = Vec::new();
        for _ in 0..4 {
            let tx = tx.clone();
            let barrier = &barrier;
            workers.push(scope.spawn(move || {
                let before = Snapshot::query();
                {
                    let _owner = ExecutionThread::new().unwrap();
                    let installed = Snapshot::query();
                    installed.assert_guarded();
                    tx.send(installed).unwrap();
                    barrier.wait();
                }
                assert_eq!(Snapshot::query(), before);
            }));
        }
        let mut active = Vec::new();
        for _ in 0..4 {
            active.push(rx.recv_timeout(Duration::from_secs(2)).unwrap());
        }
        for (i, first) in active.iter().enumerate() {
            for second in &active[i + 1..] {
                assert!(
                    first.base + first.size <= second.base
                        || second.base + second.size <= first.base
                );
            }
        }
        assert_eq!(Snapshot::query(), original);
        barrier.wait();
        for worker in workers {
            worker.join().unwrap();
        }
    });
    assert_eq!(Snapshot::query(), original);
    Fixture::complete();
}
