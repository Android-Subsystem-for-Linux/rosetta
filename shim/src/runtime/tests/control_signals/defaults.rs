use super::*;

#[test]
fn native_default_keeps_children_waitable_without_removing_the_dispatcher() {
    if Fixture::child(
        "defaults::native_default_keeps_children_waitable_without_removing_the_dispatcher",
    ) {
        return;
    }
    let fixture = Fixture::new(libc::SIG_DFL, 0);
    {
        let _owner = ExecutionThread::new().unwrap();
        let installed = Action::query();
        installed.assert_dispatcher(installed);
        assert_eq!(installed.flags & libc::SA_NOCLDWAIT, 0);
        Fixture::raise_host();
        Action::query().assert_dispatcher(installed);
        let waited = Child::spawn(41).wait();
        waited.assert_reaped(41);
        Fixture::raise_host();
        let after = Action::query();
        after.assert_dispatcher(installed);
        eprintln!("host-SIGCHLD DFL installed={installed:?} after={after:?} wait={waited:?}");
    }
    drop(fixture);
    Fixture::complete();
}

#[test]
fn explicit_ignore_preserves_kernel_autoreaping_and_the_dispatcher() {
    if Fixture::child("defaults::explicit_ignore_preserves_kernel_autoreaping_and_the_dispatcher") {
        return;
    }
    let fixture = Fixture::new(libc::SIG_IGN, 0);
    {
        let _owner = ExecutionThread::new().unwrap();
        let installed = Action::query();
        installed.assert_dispatcher(installed);
        assert_ne!(installed.flags & libc::SA_NOCLDWAIT, 0);
        Fixture::raise_host();
        Action::query().assert_dispatcher(installed);
        let waited = Child::spawn(42).wait();
        waited.assert_auto_reaped();
        Fixture::raise_host();
        let after = Action::query();
        after.assert_dispatcher(installed);
        assert_ne!(after.flags & libc::SA_NOCLDWAIT, 0);
        eprintln!("host-SIGCHLD IGN installed={installed:?} after={after:?} wait={waited:?}");
    }
    drop(fixture);
    Fixture::complete();
}

#[test]
fn default_nocldwait_retains_the_existing_kernel_autoreaping_flag() {
    if Fixture::child("defaults::default_nocldwait_retains_the_existing_kernel_autoreaping_flag") {
        return;
    }
    let fixture = Fixture::new(libc::SIG_DFL, libc::SA_NOCLDWAIT);
    {
        let _owner = ExecutionThread::new().unwrap();
        let installed = Action::query();
        installed.assert_dispatcher(installed);
        assert_ne!(installed.flags & libc::SA_NOCLDWAIT, 0);
        Fixture::raise_host();
        let waited = Child::spawn(43).wait();
        waited.assert_auto_reaped();
        let after = Action::query();
        after.assert_dispatcher(installed);
        assert_ne!(after.flags & libc::SA_NOCLDWAIT, 0);
        eprintln!(
            "host-SIGCHLD DFL+NOCLDWAIT installed={installed:?} after={after:?} wait={waited:?}"
        );
    }
    drop(fixture);
    Fixture::complete();
}
