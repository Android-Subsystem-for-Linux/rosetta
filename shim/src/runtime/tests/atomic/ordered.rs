//! 真正两个执行线程用 CASL/CASA 发布和接收普通 guest payload。
use super::*;
use std::sync::{
    Barrier,
    atomic::{AtomicU32, Ordering},
};

#[test]
#[ignore = "requires real HWCAP_ATOMICS; run the CAS device suite explicitly"]
fn release_cas_and_acquire_cas_publish_guest_payload_between_execution_threads() {
    Fixture::require_lse();
    if Fixture::child(
        "ordered::release_cas_and_acquire_cas_publish_guest_payload_between_execution_threads",
    ) {
        return;
    }
    let mut fixture = Fixture::new();
    let producer = fixture.publish(Fixture::artifact(&[
        0xf900_0041, // STR X1,[X2].
        0x88a3_fca4, // CASL W3,W4,[X5], expected=0, desired=1.
        0xd400_0001,
    ]));
    let consumer = fixture.publish(Fixture::artifact(&[
        0x5280_0023, // MOV W3,#1: CAS overwrites its expected operand on failure.
        0x88e3_7ca4, // CASA W3,W4,[X5], expected=1, desired=1.
        0x34ff_ffc3, // CBZ W3, MOV.
        0xf940_0046, // LDR X6,[X2].
        0xd400_0001,
    ]));
    let base = fixture.window.base();
    let barrier = Barrier::new(2);
    std::thread::scope(|scope| {
        let barrier = &barrier;
        let sender = scope.spawn(|| {
            let mut thread = ExecutionThread::new().unwrap();
            let flag = unsafe { &*((base + OFFSET + 8) as *const AtomicU32) };
            for round in 0..64u64 {
                flag.store(0, Ordering::Relaxed);
                unsafe {
                    ((base + OFFSET) as *mut u64).write(0);
                }
                let mut state = frame(Isa::A64);
                state.flags = 0xb000_0000;
                state.gpr[1] = DESIRED + round;
                state.gpr[2] = OFFSET;
                state.gpr[3] = 0;
                state.gpr[4] = 1;
                state.gpr[5] = OFFSET + 8;
                let mut expected = state.clone();
                expected.pc = PC + 12;
                expected.window_base = base;
                expected.exit = ExitKind::Syscall.encode(4);
                barrier.wait();
                assert_eq!(
                    unsafe { thread.run(&producer, &mut state, base) }.unwrap(),
                    Stop::Boundary(ExitKind::Syscall)
                );
                assert_eq!(state, expected);
                barrier.wait();
            }
        });
        let receiver = scope.spawn(|| {
            let mut thread = ExecutionThread::new().unwrap();
            for round in 0..64u64 {
                let mut state = frame(Isa::A64);
                state.flags = 0xb000_0000;
                state.gpr[2] = OFFSET;
                state.gpr[4] = 1;
                state.gpr[5] = OFFSET + 8;
                let mut expected = state.clone();
                expected.gpr[3] = 1;
                expected.gpr[6] = DESIRED + round;
                expected.pc = PC + 20;
                expected.window_base = base;
                expected.exit = ExitKind::Syscall.encode(4);
                barrier.wait();
                assert_eq!(
                    unsafe { thread.run(&consumer, &mut state, base) }.unwrap(),
                    Stop::Boundary(ExitKind::Syscall)
                );
                assert_eq!(
                    state, expected,
                    "CASA received stale payload in round {round}"
                );
                barrier.wait();
            }
        });
        sender.join().unwrap();
        receiver.join().unwrap();
    });
    drop(fixture);
    eprintln!(
        "CASL/CASA real two-thread message passing passed 64 rounds; finite observation is not a proof of the whole memory model"
    );
    unsafe { libc::_exit(73) }
}
