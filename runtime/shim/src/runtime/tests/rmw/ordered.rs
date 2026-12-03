//! SWPL 发布 payload，LDADDA 以零增量取得 flag；控制通道不代替 guest 顺序。
use super::*;
use std::{
    sync::{
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    time::Duration,
};

#[test]
#[ignore = "requires real FEAT_LSE; execute explicitly on supported device"]
fn release_swap_and_acquire_add_publish_between_real_execution_threads() {
    Fixture::require_lse();
    let mut fixture = Fixture::new();
    let producer = fixture.publish(Fixture::artifact(&[0xf900_0023, 0xb864_8040, 0xd400_0001]));
    // STR X3,[X1]; SWPL W4,W0,[X2]; SVC.
    let consumer = fixture.publish(Fixture::artifact(&[
        0x5280_0000,
        0xb8a0_0040,
        0x3500_0080,
        0xd100_04e7,
        0xb5ff_ff87,
        0xd400_0001,
        0xf940_0026,
        0xd400_0001,
    ]));
    // MOV0; LDADDA0; CBNZ ready; SUB(non-S) budget; CBNZ retry;
    // SVC(timeout); LDR payload; SVC. No unbounded native wait on failure.
    let base = fixture.memory.base();
    let (ready_tx, ready_rx) = mpsc::channel();
    let (start_tx, start_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let producer = &producer;
        let sender = scope.spawn(move || {
            let mut execution = ExecutionThread::new().unwrap();
            let flag = unsafe { &*((base + OFFSET + 8) as *const AtomicU32) };
            for round in 0..32u64 {
                flag.store(0, Ordering::Relaxed);
                unsafe { ((base + OFFSET) as *mut u64).write(0) };
                let mut state = frame(Isa::A64);
                state.flags = 0xb000_0000;
                state.gpr[1] = OFFSET;
                state.gpr[2] = OFFSET + 8;
                state.gpr[3] = INPUT + round;
                state.gpr[4] = 1;
                let mut expected = state.clone();
                expected.gpr[0] = 0;
                expected.pc = PC + 12;
                expected.window_base = base;
                expected.exit = ExitKind::Syscall.encode(4);
                ready_tx.send(round).unwrap();
                assert_eq!(
                    start_rx.recv_timeout(Duration::from_secs(10)).unwrap(),
                    round
                );
                assert_eq!(
                    unsafe { execution.run(producer, &mut state, base) }.unwrap(),
                    Stop::Boundary(ExitKind::Syscall)
                );
                assert_eq!(state, expected);
                assert_eq!(
                    done_rx.recv_timeout(Duration::from_secs(10)).unwrap(),
                    round
                );
            }
        });
        let consumer = &consumer;
        let receiver = scope.spawn(move || {
            let mut execution = ExecutionThread::new().unwrap();
            for round in 0..32u64 {
                let mut state = frame(Isa::A64);
                state.flags = 0xb000_0000;
                state.gpr[1] = OFFSET;
                state.gpr[2] = OFFSET + 8;
                state.gpr[7] = 100_000_000;
                let mut expected = state.clone();
                expected.gpr[0] = 1;
                expected.gpr[6] = INPUT + round;
                expected.pc = PC + 32;
                expected.window_base = base;
                expected.exit = ExitKind::Syscall.encode(4);
                assert_eq!(
                    ready_rx.recv_timeout(Duration::from_secs(10)).unwrap(),
                    round
                );
                start_tx.send(round).unwrap();
                // No Rust receive/fence between producer STR/SWPL and the
                // consumer's guest LDADDA/LDR. done only permits the next reset.
                assert_eq!(
                    unsafe { execution.run(consumer, &mut state, base) }.unwrap(),
                    Stop::Boundary(ExitKind::Syscall)
                );
                assert!(
                    state.gpr[7] > 0,
                    "guest readiness loop exhausted its diagnostic budget"
                );
                expected.gpr[7] = state.gpr[7];
                assert_eq!(state, expected);
                done_tx.send(round).unwrap();
            }
        });
        sender.join().unwrap();
        receiver.join().unwrap();
    });
}
