//! x64 多核可观察顺序：显式 fence 与 LOCK 必须禁止的结果；普通序列和 A64
//! 无围栏序列只作诊断。
use super::*;
use crate::runtime::tests::x64_fixture::Fixture;
use std::sync::{
    Barrier,
    atomic::{AtomicU64, Ordering},
    mpsc,
};

const CAPACITY: usize = 128 * 1024;
const X: u64 = 0x4000;
const Y: u64 = 0x8000;
const STACK: u64 = 0x10000;
const ROUNDS: usize = 20_000;
const NEGATIVE_ROUNDS: usize = 200_000;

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

const WRITE_XY: Program = Program::new(
    0x5000,
    &[
        0xc7, 0x07, 1, 0, 0, 0, // MOV dword [RDI],1；x=1。
        0xc7, 0x06, 1, 0, 0, 0, // MOV dword [RSI],1；y=1。
    ],
);
const READ_YX: Program = Program::new(0x5100, &[0x8b, 0x06, 0x8b, 0x0f]);
const READ_XY: Program = Program::new(0x5200, &[0x8b, 0x07, 0x8b, 0x0e]);
const LOAD_X_STORE_Y: Program = Program::new(
    0x5300,
    &[
        0x8b, 0x07, // MOV EAX,[RDI]。
        0xc7, 0x06, 1, 0, 0, 0,
    ],
);
const LOAD_Y_STORE_X: Program = Program::new(
    0x5400,
    &[
        0x8b, 0x06, // MOV EAX,[RSI]。
        0xc7, 0x07, 1, 0, 0, 0,
    ],
);
const WRITE_X: Program = Program::new(0x5500, &[0xc7, 0x07, 1, 0, 0, 0]);
const WRITE_Y: Program = Program::new(0x5600, &[0xc7, 0x06, 1, 0, 0, 0]);
const RMW_WRITE_XY: Program = Program::new(
    0x5700,
    &[
        0x83, 0x07, 1, // ADD dword [RDI],1；非LOCK内存ALU写回。
        0x83, 0x06, 1,
    ],
);
const ALU_READ_YX: Program = Program::new(
    0x5a00,
    &[
        0x31, 0xc0, 0x03, 0x06, // XOR EAX,EAX；ADD EAX,[RSI]。
        0x31, 0xc9, 0x03, 0x0f,
    ],
);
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

fn iriw(results: &[(u64, u64)]) -> bool {
    results[2] == (1, 0) && results[3] == (1, 0)
}

/// x86 TSO 禁止、但 STRONGMEM=0 不再保证的普通序列。
const PLAIN: &[Scenario] = &[
    Scenario {
        name: "MP",
        programs: &[WRITE_XY, READ_YX],
        forbidden: mp,
    },
    Scenario {
        name: "LB",
        programs: &[LOAD_X_STORE_Y, LOAD_Y_STORE_X],
        forbidden: lb,
    },
    Scenario {
        name: "IRIW",
        programs: &[WRITE_X, WRITE_Y, READ_XY, READ_YX],
        forbidden: iriw,
    },
    Scenario {
        name: "memory ALU MP",
        programs: &[RMW_WRITE_XY, ALU_READ_YX],
        forbidden: mp,
    },
];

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

#[test]
#[ignore = "STRONGMEM=0 普通序列的弱序计数: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_ordering::plain --ignored"]
fn plain_x64_sequences_report_outcomes_tso_would_forbid() {
    // 只报告当前微架构实际暴露的次数；零计数不证明 TSO。
    for scenario in PLAIN {
        let forbidden = forbidden_observations(scenario, NEGATIVE_ROUNDS);
        eprintln!(
            "plain x64 {}: {NEGATIVE_ROUNDS} rounds, TSO-forbidden={forbidden}",
            scenario.name
        );
    }
}

#[test]
#[ignore = "多核弱序负对照: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_ordering::native_a64 --ignored"]
fn native_a64_without_fences_reports_load_buffering_outcomes() {
    const LEFT: &[u32] = &[
        0xd280_0022,
        0xd281_a80e,
        0xf2a0_006e,
        0xf900_01e2,
        0xb940_020d,
        0x34ff_ffed,
        0xf841_0520,
        0xf801_0542,
        0xf801_0560,
        0xf100_05ce,
        0x54ff_ff81,
        0xd503_201f,
    ];
    const RIGHT: &[u32] = &[
        0xd280_0022,
        0xd281_a80e,
        0xf2a0_006e,
        0xf900_01e2,
        0xb940_020d,
        0x34ff_ffed,
        0xf841_0540,
        0xf801_0522,
        0xf801_0560,
        0xf100_05ce,
        0x54ff_ff81,
        0xd503_201f,
    ];
    const GATE: u64 = 0x1000;
    const READY_LEFT: u64 = 0x2000;
    const READY_RIGHT: u64 = 0x2008;
    const X: u64 = 0x10000;
    const Y: u64 = 0x400000;
    const OUT_LEFT: u64 = 0x800000;
    const OUT_RIGHT: u64 = 0xc00000;

    let mut fixture = Fixture::new(16 * 1024 * 1024);
    let compile = |fixture: &mut Fixture, pc, words: &[u32]| {
        let bytes: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        let artifact =
            Compiler::compile(Source::new(Isa::A64, pc, bytes).unwrap(), target()).unwrap();
        capture(&artifact);
        fixture.publish(artifact)
    };
    let left = compile(&mut fixture, 0x6000, LEFT);
    let right = compile(&mut fixture, 0x6100, RIGHT);
    let base = fixture.memory.base();
    let initial = |pc, output, ready| {
        let mut state = frame(Isa::A64);
        state.pc = pc;
        state.sp = 0xf00000;
        state.gpr[9] = X;
        state.gpr[10] = Y;
        state.gpr[11] = output;
        state.gpr[15] = ready;
        state.gpr[16] = GATE;
        state.window_base = base;
        state
    };
    std::thread::scope(|scope| {
        let left_worker = scope.spawn(|| {
            let mut execution = ExecutionThread::new().unwrap();
            let mut state = initial(0x6000, OUT_LEFT, READY_LEFT);
            // SAFETY: 父scope保留代码和整个窗口；独立结果槽，gate终止自旋。
            assert_eq!(
                unsafe { execution.run(&left, &mut state, base) }.unwrap(),
                Stop::Boundary(ExitKind::Fallthrough)
            );
        });
        let right_worker = scope.spawn(|| {
            let mut execution = ExecutionThread::new().unwrap();
            let mut state = initial(0x6100, OUT_RIGHT, READY_RIGHT);
            // SAFETY: 与left_worker相同；两个结果数组互不重叠。
            assert_eq!(
                unsafe { execution.run(&right, &mut state, base) }.unwrap(),
                Stop::Boundary(ExitKind::Fallthrough)
            );
        });
        // SAFETY: 三个控制槽均按8字节对齐且仍在活窗口内，guest只写一次ready。
        let (left_ready, right_ready, gate) = unsafe {
            (
                &*(base.wrapping_add(READY_LEFT) as *const AtomicU64),
                &*(base.wrapping_add(READY_RIGHT) as *const AtomicU64),
                &*(base.wrapping_add(GATE) as *const AtomicU64),
            )
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while left_ready.load(Ordering::Acquire) == 0 || right_ready.load(Ordering::Acquire) == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "native workers did not reach the start gate"
            );
            std::thread::yield_now();
        }
        gate.store(1, Ordering::Release);
        left_worker.join().unwrap();
        right_worker.join().unwrap();
    });
    let mut forbidden = 0;
    let mut outcomes = [0usize; 4];
    for index in 0..NEGATIVE_ROUNDS as u64 {
        let left = fixture.read(OUT_LEFT + index * 16);
        let right = fixture.read(OUT_RIGHT + index * 16);
        assert!(left <= 1 && right <= 1, "unexpected input: {left}/{right}");
        outcomes[(left * 2 + right) as usize] += 1;
        forbidden += usize::from(left == 1 && right == 1);
    }
    // 仅报告当前微架构实际暴露的弱序；零计数不构成任何一侧的TSO证明。
    eprintln!(
        "native A64 negative LB: {NEGATIVE_ROUNDS} rounds, forbidden={forbidden}, outcomes={outcomes:?}"
    );
}
