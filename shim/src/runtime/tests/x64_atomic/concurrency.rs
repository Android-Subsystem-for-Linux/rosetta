use super::*;
use std::sync::Barrier;

const THREADS: usize = 4;
const ROUNDS: u64 = 400;

#[test]
fn real_threads_do_not_lose_xadd_or_cmpxchg_updates_on_either_backend() {
    for lse in [false, true] {
        for xadd_op in [true, false] {
            for slot in [SLOT, SLOT + 1] {
                let mut fixture = Fixture::new(CAPACITY);
                let bytes = encoding(xadd_op, 8, true, true);
                let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
                fixture.write(slot, 0);
                let base = fixture.memory.base();
                let barrier = Barrier::new(THREADS);
                let retries = std::thread::scope(|scope| {
                    let mut workers = Vec::new();
                    for _ in 0..THREADS {
                        let code = &code;
                        let barrier = &barrier;
                        workers.push(scope.spawn(move || {
                            let mut thread = ExecutionThread::new().unwrap();
                            barrier.wait();
                            let mut retries = 0;
                            let mut expected = 0;
                            for _ in 0..ROUNDS {
                                if xadd_op {
                                    let mut guest = state_fixture(base, slot);
                                    guest.gpr[2] = 1;
                                    assert_eq!(
                                        unsafe { thread.run(code, &mut guest, base) }.unwrap(),
                                        Stop::Boundary(ExitKind::Fallthrough)
                                    );
                                } else {
                                    loop {
                                        let mut guest = state_fixture(base, slot);
                                        guest.gpr[0] = expected;
                                        guest.gpr[2] = expected.wrapping_add(1);
                                        assert_eq!(
                                            unsafe { thread.run(code, &mut guest, base) }.unwrap(),
                                            Stop::Boundary(ExitKind::Fallthrough)
                                        );
                                        if guest.gpr[0] == expected {
                                            expected = expected.wrapping_add(1);
                                            break;
                                        }
                                        expected = guest.gpr[0];
                                        retries += 1;
                                        assert!(
                                            retries < 1_000_000,
                                            "CMPXCHG retry budget exhausted"
                                        );
                                    }
                                }
                            }
                            retries
                        }));
                    }
                    workers
                        .into_iter()
                        .map(|worker| worker.join().unwrap())
                        .sum::<u64>()
                });
                assert_eq!(
                    fixture.read(slot),
                    THREADS as u64 * ROUNDS,
                    "lse={lse} xadd={xadd_op} slot={slot:#x}"
                );
                eprintln!(
                    "x64 atomic concurrency lse={lse} xadd={xadd_op} slot={slot:#x}: {} updates, cmpxchg retries={retries}",
                    THREADS as u64 * ROUNDS
                );
            }
        }
    }
}

fn state_fixture(base: u64, slot: u64) -> Frame {
    let mut state = frame(Isa::X64);
    state.pc = PC;
    state.gpr[3] = slot;
    state.gpr[4] = STACK;
    state.flags = 0x202;
    state.fpcr = 0x0040_0000;
    state.fpsr = 0x0800_0001;
    state.window_base = base;
    state
}

#[test]
fn overlapping_aligned_and_unaligned_updates_preserve_both_counters() {
    const ROUNDS: u64 = 33_000;
    for lse in [false, true] {
        let mut fixture = Fixture::new(CAPACITY);
        let code = fixture.publish(Fixture::artifact(
            PC,
            &encoding(true, 4, true, true),
            Fixture::x64_target(lse),
        ));
        fixture.write(SLOT, 0);
        let base = fixture.memory.base();
        let barrier = Barrier::new(THREADS);
        std::thread::scope(|scope| {
            for index in 0..THREADS {
                let code = &code;
                let barrier = &barrier;
                scope.spawn(move || {
                    let mut thread = ExecutionThread::new().unwrap();
                    let aligned = index % 2 == 0;
                    barrier.wait();
                    for _ in 0..ROUNDS {
                        let mut guest = state_fixture(base, if aligned { SLOT } else { SLOT + 2 });
                        guest.gpr[2] = if aligned { 1 } else { 1 << 16 };
                        assert_eq!(
                            unsafe { thread.run(code, &mut guest, base) }.unwrap(),
                            Stop::Boundary(ExitKind::Fallthrough)
                        );
                    }
                });
            }
        });
        let count = (THREADS as u64 / 2) * ROUNDS;
        assert!(count > u64::from(u16::MAX));
        assert_eq!(
            fixture.read(SLOT),
            count | ((count & 0xffff) << 32),
            "lse={lse}: overlapping bytes must survive carries"
        );
        eprintln!("x64 atomic mixed alignment lse={lse}: aligned and unaligned counters={count}");
    }
}
