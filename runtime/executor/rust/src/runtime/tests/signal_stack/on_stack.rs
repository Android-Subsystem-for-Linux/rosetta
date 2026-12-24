mod probe;

use super::*;
use probe::TrapProbe;

#[test]
fn native_breakpoints_with_normal_and_bad_sp_reach_the_requested_altstack() {
    if Fixture::child(
        "on_stack::native_breakpoints_with_normal_and_bad_sp_reach_the_requested_altstack",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let disabled = Snapshot::disable();
    {
        // 必须在进程第一次 Registration 之前安装；observer 自身明确要求 ONSTACK。
        let probe = TrapProbe::install(true);
        {
            let _owner = ExecutionThread::new().unwrap();
            let installed = Snapshot::query();
            installed.assert_guarded();
            let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
            assert_eq!(
                unsafe { libc::sigaction(libc::SIGTRAP, std::ptr::null(), &mut action) },
                0
            );
            assert_ne!(action.sa_flags & libc::SA_ONSTACK, 0);
            for bad_sp in [None, Some(8), Some(0)] {
                let observed = probe.trap(bad_sp);
                assert_eq!(observed.calls, 1);
                assert_eq!(
                    (observed.signal, observed.code),
                    (libc::SIGTRAP, libc::TRAP_BRKPT)
                );
                assert!(
                    installed.contains(observed.handler_sp),
                    "{observed:?} outside {installed:?}"
                );
                if let Some(bad) = bad_sp {
                    assert_eq!(observed.interrupted_sp, bad);
                    assert_ne!(observed.restored_sp, 0);
                    assert!(!installed.contains(observed.restored_sp));
                } else {
                    assert!(!installed.contains(observed.interrupted_sp));
                }
                assert_eq!(Snapshot::query(), installed);
                eprintln!(
                    "signal-stack ONSTACK bad_sp={bad_sp:?} observed={observed:?} installed={installed:?}"
                );
            }
        }
        assert_eq!(Snapshot::query(), disabled);
    }
    drop(fixture);
    Fixture::complete();
}

#[test]
fn an_original_handler_without_onstack_runs_on_the_execution_signal_stack() {
    // A64 generated code runs with the hardware SP on the guest stack, so the
    // dispatcher always asks for the alternate stack. A forwarded handler that
    // did not request it therefore runs on the registered execution stack.
    if Fixture::child(
        "on_stack::an_original_handler_without_onstack_runs_on_the_execution_signal_stack",
    ) {
        return;
    }
    let mut fixture = Fixture::new();
    let foreign = fixture.foreign();
    let ordinary = Snapshot::ordinary_thread_stack();
    {
        let probe = TrapProbe::install(false);
        // 独立child尚未登记ExecutionThread，这是真实原生控制样本。
        let native = probe.trap(None);
        assert_eq!(native.calls, 1);
        assert_eq!(
            (native.signal, native.code),
            (libc::SIGTRAP, libc::TRAP_BRKPT)
        );
        assert!(ordinary.contains(&native.handler_sp));
        assert!(!foreign.contains(native.handler_sp));
        eprintln!(
            "signal-stack native !ONSTACK observed={native:?} foreign={foreign:?} ordinary={ordinary:?}"
        );
        {
            let _owner = ExecutionThread::new().unwrap();
            let installed = Snapshot::query();
            installed.assert_guarded();
            let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
            assert_eq!(
                unsafe { libc::sigaction(libc::SIGTRAP, std::ptr::null(), &mut action) },
                0
            );
            assert_ne!(action.sa_flags & libc::SA_ONSTACK, 0);
            let forwarded = probe.trap(None);
            assert_eq!(forwarded.calls, 1);
            assert_eq!(
                (forwarded.signal, forwarded.code),
                (native.signal, native.code)
            );
            assert!(installed.contains(forwarded.handler_sp));
            assert!(!foreign.contains(forwarded.handler_sp));
            assert_eq!(Snapshot::query(), installed);
            eprintln!(
                "signal-stack dispatcher ONSTACK for !ONSTACK original observed={forwarded:?} installed={installed:?} ordinary={ordinary:?}"
            );
        }
        assert_eq!(Snapshot::query(), foreign);
    }
    fixture.assert_foreign_untouched();
    drop(fixture);
    Fixture::complete();
}
