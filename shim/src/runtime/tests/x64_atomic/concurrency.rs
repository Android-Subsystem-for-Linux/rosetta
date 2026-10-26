use super::*;
use std::sync::Barrier;

const THREADS: usize = 4;
const ROUNDS: u64 = 400;

struct Contention {
    lse: bool,
    xadd: bool,
    slot: u64,
    controlled: bool,
}

impl Contention {
    fn run(&self) {
        let mut fixture = Fixture::new(CAPACITY);
        let bytes = encoding(self.xadd, 8, true, true);
        let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(self.lse)));
        fixture.write(self.slot, 0);
        let base = fixture.memory.base();
        let barrier = Barrier::new(THREADS);
        let (retries, interruptions) = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..THREADS)
                .map(|_| {
                    let code = &code;
                    let barrier = &barrier;
                    scope.spawn(move || self.worker(code, barrier, base))
                })
                .collect();
            workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .fold((0, 0), |(retries, interruptions), (retry, interrupted)| {
                    (retries + retry, interruptions + interrupted)
                })
        });
        assert_eq!(
            fixture.read(self.slot),
            THREADS as u64 * ROUNDS,
            "lse={} xadd={} slot={:#x} controlled={}",
            self.lse,
            self.xadd,
            self.slot,
            self.controlled
        );
        eprintln!(
            "x64 atomic concurrency lse={} xadd={} slot={:#x} controlled={}: updates={} retries={retries} interruptions={interruptions}",
            self.lse,
            self.xadd,
            self.slot,
            self.controlled,
            THREADS as u64 * ROUNDS
        );
    }

    fn worker(&self, code: &Executable, barrier: &Barrier, base: u64) -> (u64, u64) {
        let (mut execution, wake) = if self.controlled {
            crate::runtime::tests::interrupt::mask::install();
            // SAFETY: 当前线程在登记前初始化一个sigset，仅追加内部Wake要求的出生屏蔽位。
            unsafe {
                let mut control: libc::sigset_t = std::mem::zeroed();
                assert_eq!(libc::sigemptyset(&mut control), 0);
                assert_eq!(libc::sigaddset(&mut control, libc::SIGCHLD), 0);
                assert_eq!(
                    libc::pthread_sigmask(libc::SIG_BLOCK, &control, std::ptr::null_mut()),
                    0
                );
            }
            let (execution, wake) = ExecutionThread::new_with_wake().unwrap();
            (execution, Some(wake))
        } else {
            (ExecutionThread::new().unwrap(), None)
        };
        barrier.wait();
        let mut retries = 0;
        let mut interruptions = 0;
        let mut expected: u64 = 0;
        for _ in 0..ROUNDS {
            loop {
                let mut guest = state_fixture(base, self.slot);
                guest.gpr[0] = expected;
                guest.gpr[2] = if self.xadd {
                    1
                } else {
                    expected.wrapping_add(1)
                };
                interruptions += self.complete(&mut execution, code, &mut guest, base);
                if self.xadd {
                    break;
                }
                if guest.gpr[0] == expected {
                    expected = expected.wrapping_add(1);
                    break;
                }
                expected = guest.gpr[0];
                retries += 1;
                assert!(retries < 1_000_000, "CMPXCHG retry budget exhausted");
            }
        }
        drop(execution);
        drop(wake);
        (retries, interruptions)
    }

    fn complete(
        &self,
        execution: &mut ExecutionThread,
        code: &Executable,
        guest: &mut Frame,
        base: u64,
    ) -> u64 {
        let mut interruptions = 0;
        loop {
            // SAFETY: 父scope持有代码和共享可写窗口，单条原子操作只访问给定槽。
            match unsafe { execution.run(code, guest, base) }.unwrap() {
                Stop::Boundary(ExitKind::Fallthrough) => return interruptions,
                Stop::Interrupted => {
                    assert!(self.controlled);
                    interruptions += 1;
                    assert!(execution.acknowledge_interrupt().unwrap());
                    if guest.pc == code.artifact().source().end() {
                        return interruptions;
                    }
                    assert_eq!(guest.pc, PC, "only an uncommitted instruction may retry");
                }
                other => panic!("concurrent atomic stop: {other:?}"),
            }
        }
    }
}

#[test]
fn real_threads_do_not_lose_xadd_or_cmpxchg_updates_on_either_backend() {
    for lse in [false, true] {
        for xadd in [true, false] {
            for slot in [SLOT, SLOT + 1, SLOT + 15, 0x7000 - 3] {
                Contention {
                    lse,
                    xadd,
                    slot,
                    controlled: false,
                }
                .run();
                if slot & 15 > 8 {
                    Contention {
                        lse,
                        xadd,
                        slot,
                        controlled: true,
                    }
                    .run();
                }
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
