//! x64 多核可观察顺序：显式 fence 与 LOCK 必须禁止的结果。
use super::*;
use crate::runtime::tests::x64_fixture::Fixture;
use std::sync::{Barrier, mpsc};

const CAPACITY: usize = 128 * 1024;
const X: u64 = 0x4000;
const Y: u64 = 0x8000;
const STACK: u64 = 0x10000;
const ROUNDS: usize = 20_000;

#[derive(Clone, Copy)]
struct Program {
    pc: u64,
    bytes: &'static [u8],
}

impl Program {
    const fn new(pc: u64, bytes: &'static [u8]) -> Self {
        Self { pc, bytes }
    }

    fn compile(self, fixture: &mut Fixture) -> Arc<Executable> {
        let artifact = Compiler::compile(
            Source::new(Isa::X64, self.pc, self.bytes.to_vec()).unwrap(),
            target(),
        )
        .unwrap_or_else(|error| panic!("pc={:#x}: {error}", self.pc));
        capture(&artifact);
        fixture.publish(artifact)
    }

    fn initial(self, base: u64) -> Frame {
        let mut state = frame(Isa::X64);
        state.pc = self.pc;
        state.sp = STACK;
        state.gpr[4] = STACK;
        state.gpr[6] = Y;
        state.gpr[7] = X;
        state.window_base = base;
        state
    }
}

struct Scenario {
    name: &'static str,
    programs: &'static [Program],
    forbidden: fn(&[(u64, u64)]) -> bool,
}

const SFENCE_WRITE_XY: Program = Program::new(
    0x5b00,
    &[
        0xc7, 0x07, 1, 0, 0, 0, // MOV dword [RDI],1。
        0x0f, 0xae, 0xf8, // SFENCE。
        0xc7, 0x06, 1, 0, 0, 0,
    ],
);
const LFENCE_READ_YX: Program = Program::new(
    0x5c00,
    &[
        0x8b, 0x06, // MOV EAX,[RSI]。
        0x0f, 0xae, 0xe8, // LFENCE。
        0x8b, 0x0f,
    ],
);
const MFENCE_LOAD_X_STORE_Y: Program = Program::new(
    0x5d00,
    &[
        0x8b, 0x07, // MOV EAX,[RDI]。
        0x0f, 0xae, 0xf0, // MFENCE。
        0xc7, 0x06, 1, 0, 0, 0,
    ],
);
const MFENCE_LOAD_Y_STORE_X: Program = Program::new(
    0x5e00,
    &[
        0x8b, 0x06, // MOV EAX,[RSI]。
        0x0f, 0xae, 0xf0, // MFENCE。
        0xc7, 0x07, 1, 0, 0, 0,
    ],
);
const MFENCE_STORE_X_LOAD_Y: Program = Program::new(
    0x5f00,
    &[
        0xc7, 0x07, 1, 0, 0, 0, // MOV dword [RDI],1。
        0x0f, 0xae, 0xf0, // MFENCE。
        0x8b, 0x06, // MOV EAX,[RSI]。
    ],
);
const MFENCE_STORE_Y_LOAD_X: Program = Program::new(
    0x6000,
    &[
        0xc7, 0x06, 1, 0, 0, 0, // MOV dword [RSI],1。
        0x0f, 0xae, 0xf0, // MFENCE。
        0x8b, 0x07, // MOV EAX,[RDI]。
    ],
);
const LOCK_STORE_X_LOAD_Y: Program = Program::new(
    0x6100,
    &[
        0xc7, 0x07, 1, 0, 0, 0, // MOV dword [RDI],1。
        0xf0, 0x83, 0x0c, 0x24, 0, // LOCK OR dword [RSP],0。
        0x8b, 0x06, // MOV EAX,[RSI]。
    ],
);
const LOCK_STORE_Y_LOAD_X: Program = Program::new(
    0x6200,
    &[
        0xc7, 0x06, 1, 0, 0, 0, // MOV dword [RSI],1。
        0xf0, 0x83, 0x0c, 0x24, 0, // LOCK OR dword [RSP],0。
        0x8b, 0x07, // MOV EAX,[RDI]。
    ],
);

fn mp(results: &[(u64, u64)]) -> bool {
    results[1] == (1, 0)
}

fn lb(results: &[(u64, u64)]) -> bool {
    results[0].0 == 1 && results[1].0 == 1
}

fn sb(results: &[(u64, u64)]) -> bool {
    results[0].0 == 0 && results[1].0 == 0
}

/// 显式 fence 与 LOCK 前缀仍须禁止的结果。
const FENCED: &[Scenario] = &[
    Scenario {
        name: "SFENCE/LFENCE MP",
        programs: &[SFENCE_WRITE_XY, LFENCE_READ_YX],
        forbidden: mp,
    },
    Scenario {
        name: "MFENCE LB",
        programs: &[MFENCE_LOAD_X_STORE_Y, MFENCE_LOAD_Y_STORE_X],
        forbidden: lb,
    },
    Scenario {
        name: "MFENCE SB",
        programs: &[MFENCE_STORE_X_LOAD_Y, MFENCE_STORE_Y_LOAD_X],
        forbidden: sb,
    },
    Scenario {
        name: "LOCK OR SB",
        programs: &[LOCK_STORE_X_LOAD_Y, LOCK_STORE_Y_LOAD_X],
        forbidden: sb,
    },
];

fn forbidden_observations(scenario: &Scenario, rounds: usize) -> usize {
    let mut fixture = Fixture::new(CAPACITY);
    let code: Vec<_> = scenario
        .programs
        .iter()
        .map(|program| program.compile(&mut fixture))
        .collect();
    let base = fixture.memory.base();
    let barrier = Barrier::new(code.len());
    let mut forbidden = 0;
    std::thread::scope(|scope| {
        let (done_tx, done_rx) = mpsc::channel();
        let mut starts = Vec::new();
        let mut workers = Vec::new();
        for (index, program) in code.iter().enumerate() {
            let (start_tx, start_rx) = mpsc::channel();
            starts.push(start_tx);
            let done = done_tx.clone();
            let barrier = &barrier;
            let source = scenario.programs[index];
            workers.push(scope.spawn(move || {
                let mut execution = ExecutionThread::new().unwrap();
                while start_rx.recv().is_ok() {
                    barrier.wait();
                    let mut state = source.initial(base);
                    // SAFETY: 父scope保留代码和可写窗口；每段程序有限且只访问X/Y。
                    assert_eq!(
                        unsafe { execution.run(program, &mut state, base) }.unwrap(),
                        Stop::Boundary(ExitKind::Fallthrough)
                    );
                    done.send((index, (state.gpr[0], state.gpr[1]))).unwrap();
                }
            }));
        }
        drop(done_tx);
        for _ in 0..rounds {
            fixture.write(X, 0);
            fixture.write(Y, 0);
            for start in &starts {
                start.send(()).unwrap();
            }
            let mut results = vec![(0, 0); code.len()];
            for _ in 0..code.len() {
                let (index, result) = done_rx.recv().unwrap();
                results[index] = result;
            }
            forbidden += usize::from((scenario.forbidden)(&results));
        }
        drop(starts);
        for worker in workers {
            worker.join().unwrap();
        }
    });
    forbidden
}

#[test]
fn fenced_and_locked_x64_sequences_forbid_reordering() {
    for scenario in FENCED {
        let forbidden = forbidden_observations(scenario, ROUNDS);
        assert_eq!(forbidden, 0, "{} exposed a reordering", scenario.name);
        eprintln!("x64 {}: {ROUNDS} rounds, forbidden=0", scenario.name);
    }
}
