use super::*;

#[test]
fn one_shot_host_handler_runs_once_and_leaves_default_child_waiting_effective() {
    if Fixture::child(
        "oneshot::one_shot_host_handler_runs_once_and_leaves_default_child_waiting_effective",
    ) {
        return;
    }
    let fixture = Fixture::new(Fixture::custom(), libc::SA_SIGINFO | libc::SA_RESETHAND);
    Fixture::reset_calls();
    {
        let _owner = ExecutionThread::new().unwrap();
        let installed = Action::query();
        installed.assert_dispatcher(installed);
        Fixture::raise_host();
        Fixture::assert_calls(1);
        Action::query().assert_dispatcher(installed);
        Fixture::raise_host();
        Fixture::assert_calls(1);
        let waited = Child::spawn(44).wait();
        waited.assert_reaped(44);
        Fixture::assert_calls(1);
        let after = Action::query();
        after.assert_dispatcher(installed);
        eprintln!(
            "host-SIGCHLD RESETHAND calls=1 installed={installed:?} after={after:?} wait={waited:?}"
        );
    }
    drop(fixture);
    Fixture::complete();
}

#[test]
fn one_shot_nocldwait_matches_native_flag_retention_and_autoreaping() {
    if Fixture::child("oneshot::one_shot_nocldwait_matches_native_flag_retention_and_autoreaping") {
        return;
    }
    let flags = libc::SA_SIGINFO | libc::SA_RESETHAND | libc::SA_NOCLDWAIT;
    let fixture = Fixture::new(Fixture::custom(), flags);
    // 先于任何Registration的真实原生样本；RESETHAND只重设handler，不清flags。
    Fixture::reset_calls();
    Fixture::raise_host();
    Fixture::assert_calls(1);
    let native = Action::query();
    assert_eq!(native.handler, libc::SIG_DFL);
    assert_ne!(native.flags & libc::SA_NOCLDWAIT, 0);
    let native_wait = Child::spawn(45).wait();
    native_wait.assert_auto_reaped();
    Fixture::assert_calls(1);
    eprintln!(
        "host-SIGCHLD native RESETHAND+NOCLDWAIT calls=1 action={native:?} wait={native_wait:?}"
    );

    Fixture::set(Fixture::custom(), flags);
    Fixture::reset_calls();
    {
        let _owner = ExecutionThread::new().unwrap();
        let installed = Action::query();
        installed.assert_dispatcher(installed);
        Fixture::raise_host();
        Fixture::assert_calls(1);
        let after_first = Action::query();
        after_first.assert_dispatcher(installed);
        assert_eq!(
            after_first.flags & libc::SA_NOCLDWAIT,
            native.flags & libc::SA_NOCLDWAIT
        );
        Fixture::raise_host();
        Fixture::assert_calls(1);
        let waited = Child::spawn(46).wait();
        waited.assert_auto_reaped();
        Fixture::assert_calls(1);
        let after = Action::query();
        after.assert_dispatcher(installed);
        assert_eq!(
            after.flags & libc::SA_NOCLDWAIT,
            native.flags & libc::SA_NOCLDWAIT
        );
        eprintln!(
            "host-SIGCHLD dispatcher RESETHAND+NOCLDWAIT calls=1 installed={installed:?} after={after:?} wait={waited:?}"
        );
    }
    drop(fixture);
    Fixture::complete();
}
