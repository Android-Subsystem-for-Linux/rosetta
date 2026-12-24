//! 冷 bind 的真实 pthread mask 契约；没有合成信号风暴或 Runtime 测试 hook。
use super::*;

mod snapshot;

use snapshot::Snapshot;

const FIVE: [i32; 5] = [
    libc::SIGSEGV,
    libc::SIGBUS,
    libc::SIGILL,
    libc::SIGFPE,
    libc::SIGTRAP,
];
const CONTROL: i32 = libc::SIGCHLD;

#[test]
fn all_managed_mask_combinations_bind_and_restore_only_the_control_bit() {
    if isolated_in(
        module_path!(),
        "all_managed_mask_combinations_bind_and_restore_only_the_control_bit",
    ) {
        return;
    }
    let original = Snapshot::query();
    let code = executable(Isa::A64, &0xd503_201fu32.to_le_bytes());
    for combination in 0..32 {
        for blocked in [false, true] {
            let before = original.configured(combination, blocked);
            before.apply();
            let mut execution = ExecutionThread::new().unwrap();
            let (reader, writer) = support::pipe2(libc::O_CLOEXEC | libc::O_NONBLOCK);
            execution.bind_interrupt(reader).unwrap();
            let expected = before.with(CONTROL, false);
            assert_eq!(
                Snapshot::query().bits(),
                expected.bits(),
                "combination={combination} CHLD={blocked} after bind"
            );
            assert!(!execution.acknowledge_interrupt().unwrap());
            let mut state = frame(Isa::A64);
            // SAFETY: 已发布的NOP不访问guest内存；所有Frame和代码都保持存活。
            assert_eq!(
                unsafe { execution.run(&code, &mut state, 0) }.unwrap(),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(Snapshot::query().bits(), expected.bits());
            drop(execution);
            assert_eq!(
                Snapshot::query().bits(),
                before.bits(),
                "combination={combination} CHLD={blocked} after Drop"
            );
            drop(writer);
        }
    }
    original.apply();
    eprintln!("control mask success combinations=64; five managed and unrelated bits preserved");
    isolated_complete();
}

#[test]
fn failed_control_bind_restores_all_six_and_preserves_unrelated_mask_bits() {
    if isolated_in(
        module_path!(),
        "failed_control_bind_restores_all_six_and_preserves_unrelated_mask_bits",
    ) {
        return;
    }
    let original = Snapshot::query();
    for combination in 0..32 {
        for blocked in [false, true] {
            let before = original.configured(combination, blocked);
            before.apply();
            let mut execution = ExecutionThread::new().unwrap();
            let (reader, writer) = support::pipe2(libc::O_CLOEXEC); // FIFO, but missing required NONBLOCK.
            let error = execution.bind_interrupt(reader).unwrap_err();
            assert_eq!(error.raw_os_error(), Some(libc::EINVAL));
            assert_eq!(
                Snapshot::query().bits(),
                before.bits(),
                "combination={combination} CHLD={blocked} failed bind"
            );
            drop(execution);
            assert_eq!(
                Snapshot::query().bits(),
                before.bits(),
                "combination={combination} CHLD={blocked} failed owner Drop"
            );
            drop(writer);
        }
    }
    original.apply();
    eprintln!("control mask failure combinations=64; original six and unrelated bits restored");
    isolated_complete();
}

#[test]
fn dropping_a_bound_owner_preserves_later_caller_changes_outside_control() {
    if isolated_in(
        module_path!(),
        "dropping_a_bound_owner_preserves_later_caller_changes_outside_control",
    ) {
        return;
    }
    let original = Snapshot::query();
    let code = executable(Isa::A64, &0xd503_201fu32.to_le_bytes());
    for blocked in [false, true] {
        let before = original.configured(0b10101, blocked);
        before.apply();
        let mut execution = ExecutionThread::new().unwrap();
        let (reader, writer) = support::pipe2(libc::O_CLOEXEC | libc::O_NONBLOCK);
        execution.bind_interrupt(reader).unwrap();
        let mut state = frame(Isa::A64);
        // SAFETY: 已发布的NOP无guest访存，首次执行建立私有排他通知源。
        assert_eq!(
            unsafe { execution.run(&code, &mut state, 0) }.unwrap(),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        let changed = before
            .configured(0b01010, false)
            .with(libc::SIGUSR1, false)
            .with(libc::SIGUSR2, true);
        changed.apply();
        drop(execution);
        assert_eq!(
            Snapshot::query().bits(),
            changed.with(CONTROL, blocked).bits()
        );
        drop(writer);
    }
    original.apply();
    eprintln!(
        "control mask Drop restored only CHLD; caller changes to the other five/USR signals survived"
    );
    isolated_complete();
}
