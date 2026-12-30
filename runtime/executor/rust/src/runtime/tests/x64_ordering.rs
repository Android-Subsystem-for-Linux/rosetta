//! x64 多核可观察顺序：显式 fence 与 LOCK 必须禁止的结果。
use super::*;
use crate::{
    runtime::tests::x64_fixture::Fixture,
    soft_mmu::SoftMmuMode,
    target::{A64Features, Target, X64AddressWidth, X64TsoMode},
};
use std::{
    collections::BTreeSet,
    sync::{Barrier, mpsc},
};

const CAPACITY: usize = 128 * 1024;
const X: u64 = 0x4000;
const Y: u64 = 0x8000;
const STACK: u64 = 0x10000;
const ROUNDS: usize = 20_000;
const TSO_ROUNDS: usize = 5_000;

#[derive(Clone, Copy)]
struct Program {
    pc: u64,
    bytes: &'static [u8],
}

impl Program {
    const fn new(pc: u64, bytes: &'static [u8]) -> Self {
        Self { pc, bytes }
    }

    fn compile_for(
        self,
        fixture: &mut Fixture,
        compile_target: Target,
        force_half_barrier: bool,
    ) -> Arc<Executable> {
        let unaligned: Option<BTreeSet<u64>> =
            force_half_barrier.then(|| (self.pc..self.pc + self.bytes.len() as u64).collect());
        let artifact = Compiler::compile_with_tso(
            Source::new(Isa::X64, self.pc, self.bytes.to_vec()).unwrap(),
            compile_target,
            SoftMmuMode::Direct,
            unaligned.as_ref(),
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
    forbidden: fn(&[(u64, u64)], (u64, u64)) -> bool,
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

fn mp(results: &[(u64, u64)], _: (u64, u64)) -> bool {
    results[1] == (1, 0)
}

fn lb(results: &[(u64, u64)], _: (u64, u64)) -> bool {
    results[0].0 == 1 && results[1].0 == 1
}

fn sb(results: &[(u64, u64)], _: (u64, u64)) -> bool {
    results[0].0 == 0 && results[1].0 == 0
}

fn two_plus_two_w(_: &[(u64, u64)], final_xy: (u64, u64)) -> bool {
    final_xy == (1, 1)
}

fn iriw(results: &[(u64, u64)], _: (u64, u64)) -> bool {
    results[2] == (1, 0) && results[3] == (1, 0)
}

// 无显式 fence 的纯 TSO Litmus 序列
const PLAIN_WRITE_XY: Program = Program::new(
    0x6300,
    &[
        0xc7, 0x07, 1, 0, 0, 0, // MOV dword [RDI], 1
        0xc7, 0x06, 1, 0, 0, 0, // MOV dword [RSI], 1
    ],
);
const PLAIN_READ_YX: Program = Program::new(
    0x6400,
    &[
        0x8b, 0x06, // MOV EAX, [RSI]
        0x8b, 0x0f, // MOV ECX, [RDI]
    ],
);
const PLAIN_LOAD_X_STORE_Y: Program = Program::new(
    0x6500,
    &[
        0x8b, 0x07, // MOV EAX, [RDI]
        0xc7, 0x06, 1, 0, 0, 0, // MOV dword [RSI], 1
    ],
);
const PLAIN_LOAD_Y_STORE_X: Program = Program::new(
    0x6600,
    &[
        0x8b, 0x06, // MOV EAX, [RSI]
        0xc7, 0x07, 1, 0, 0, 0, // MOV dword [RDI], 1
    ],
);
const PLAIN_2W_XY: Program = Program::new(
    0x6700,
    &[
        0xc7, 0x07, 1, 0, 0, 0, // MOV dword [RDI], 1
        0xc7, 0x06, 2, 0, 0, 0, // MOV dword [RSI], 2
    ],
);
const PLAIN_2W_YX: Program = Program::new(
    0x6800,
    &[
        0xc7, 0x06, 1, 0, 0, 0, // MOV dword [RSI], 1
        0xc7, 0x07, 2, 0, 0, 0, // MOV dword [RDI], 2
    ],
);
const PLAIN_WRITE_X: Program = Program::new(0x6900, &[0xc7, 0x07, 1, 0, 0, 0]);
const PLAIN_WRITE_Y: Program = Program::new(0x6a00, &[0xc7, 0x06, 1, 0, 0, 0]);
const PLAIN_READ_XY: Program = Program::new(0x6b00, &[0x8b, 0x07, 0x8b, 0x0e]);
const SIMD_WRITE_XY: Program = Program::new(
    0x6c00,
    &[
        0xb8, 1, 0, 0, 0, // MOV EAX, 1
        0x66, 0x0f, 0x6e, 0xc0, // MOVD XMM0, EAX
        0x0f, 0x11, 0x07, // MOVUPS [RDI], XMM0
        0x0f, 0x11, 0x06, // MOVUPS [RSI], XMM0
    ],
);
const SIMD_READ_YX: Program = Program::new(
    0x6d00,
    &[
        0x0f, 0x10, 0x06, // MOVUPS XMM0, [RSI]
        0x0f, 0x10, 0x0f, // MOVUPS XMM1, [RDI]
        0x66, 0x0f, 0x7e, 0xc0, // MOVD EAX, XMM0
        0x66, 0x0f, 0x7e, 0xc9, // MOVD ECX, XMM1
    ],
);

const SCALAR_TSO: &[Scenario] = &[
    Scenario {
        name: "ScalarTso MP",
        programs: &[PLAIN_WRITE_XY, PLAIN_READ_YX],
        forbidden: mp,
    },
    Scenario {
        name: "ScalarTso LB",
        programs: &[PLAIN_LOAD_X_STORE_Y, PLAIN_LOAD_Y_STORE_X],
        forbidden: lb,
    },
    Scenario {
        name: "ScalarTso 2+2W",
        programs: &[PLAIN_2W_XY, PLAIN_2W_YX],
        forbidden: two_plus_two_w,
    },
    Scenario {
        name: "ScalarTso IRIW",
        programs: &[PLAIN_WRITE_X, PLAIN_WRITE_Y, PLAIN_READ_XY, PLAIN_READ_YX],
        forbidden: iriw,
    },
    Scenario {
        name: "ScalarTso SB+MFENCE",
        programs: &[MFENCE_STORE_X_LOAD_Y, MFENCE_STORE_Y_LOAD_X],
        forbidden: sb,
    },
];

/// StoreRelease (LDR + STLR) 严格禁止 LB 与 2+2W（不保证 MP/IRIW）。
const STORE_RELEASE: &[Scenario] = &[
    Scenario {
        name: "StoreRelease LB",
        programs: &[PLAIN_LOAD_X_STORE_Y, PLAIN_LOAD_Y_STORE_X],
        forbidden: lb,
    },
    Scenario {
        name: "StoreRelease 2+2W",
        programs: &[PLAIN_2W_XY, PLAIN_2W_YX],
        forbidden: two_plus_two_w,
    },
];

const FULL_SIMD_TSO: &[Scenario] = &[Scenario {
    name: "Full SIMD MP",
    programs: &[SIMD_WRITE_XY, SIMD_READ_YX],
    forbidden: mp,
}];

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

fn forbidden_observations(
    scenario: &Scenario,
    compile_target: Target,
    force_half_barrier: bool,
    rounds: usize,
) -> usize {
    let mut fixture = Fixture::new(CAPACITY);
    let code: Vec<_> = scenario
        .programs
        .iter()
        .map(|program| program.compile_for(&mut fixture, compile_target, force_half_barrier))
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
            fixture.write(X + 8, 0);
            fixture.write(Y, 0);
            fixture.write(Y + 8, 0);
            for start in &starts {
                start.send(()).unwrap();
            }
            let mut results = vec![(0, 0); code.len()];
            for _ in 0..code.len() {
                let (index, result) = done_rx.recv().unwrap();
                results[index] = result;
            }
            let final_xy = (fixture.read(X) & 0xffff_ffff, fixture.read(Y) & 0xffff_ffff);
            forbidden += usize::from((scenario.forbidden)(&results, final_xy));
        }
        drop(starts);
        for worker in workers {
            worker.join().unwrap();
        }
    });
    forbidden
}

fn ordering_rounds(default: usize) -> usize {
    match std::env::var("SHIM_ORDERING_ROUNDS") {
        Ok(raw) => {
            let parsed = raw
                .parse::<usize>()
                .unwrap_or_else(|e| panic!("invalid SHIM_ORDERING_ROUNDS={raw:?}: {e}"));
            assert!(parsed > 0, "SHIM_ORDERING_ROUNDS must be > 0");
            parsed
        }
        Err(std::env::VarError::NotPresent) => default,
        Err(e) => panic!("failed to read SHIM_ORDERING_ROUNDS: {e}"),
    }
}

#[test]
fn fenced_and_locked_x64_sequences_forbid_reordering() {
    let compile_target = target();
    let rounds = ordering_rounds(ROUNDS);
    for scenario in FENCED {
        let forbidden = forbidden_observations(scenario, compile_target, false, rounds);
        assert_eq!(forbidden, 0, "{} exposed a reordering", scenario.name);
        eprintln!("x64 {}: {rounds} rounds, forbidden=0", scenario.name);
    }
}

#[test]
fn tso_modes_forbid_reordering_across_litmus_suites() {
    let host = target();
    let rounds = ordering_rounds(TSO_ROUNDS);
    for scenario in SCALAR_TSO {
        let forbidden = forbidden_observations(
            scenario,
            host.with_x64_tso(X64TsoMode::ScalarTso),
            false,
            rounds,
        );
        assert_eq!(forbidden, 0, "{} exposed a reordering", scenario.name);
        eprintln!("x64 {}: {rounds} rounds, forbidden=0", scenario.name);
    }
    for scenario in STORE_RELEASE {
        let forbidden = forbidden_observations(
            scenario,
            host.with_x64_tso(X64TsoMode::StoreRelease),
            false,
            rounds,
        );
        assert_eq!(forbidden, 0, "{} exposed a reordering", scenario.name);
        eprintln!("x64 {}: {rounds} rounds, forbidden=0", scenario.name);
    }
    for scenario in FULL_SIMD_TSO {
        let forbidden =
            forbidden_observations(scenario, host.with_x64_tso(X64TsoMode::Full), false, rounds);
        assert_eq!(forbidden, 0, "{} exposed a reordering", scenario.name);
        eprintln!("x64 {}: {rounds} rounds, forbidden=0", scenario.name);
    }
    // 关闭 LRCPC 验证无 LRCPC 宿主路径（LDR+DMB ISHLD / ARMv8.0 STLR）。
    let no_lrcpc = A64Features::new(false, false);
    let no_lrcpc_target = Target::new(no_lrcpc, no_lrcpc)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48)
        .with_x64_tso(X64TsoMode::ScalarTso);
    for scenario in &SCALAR_TSO[..3] {
        let forbidden = forbidden_observations(scenario, no_lrcpc_target, false, rounds);
        assert_eq!(
            forbidden, 0,
            "{} (no-LRCPC LDR+DMB ISHLD / STLR) exposed a reordering",
            scenario.name
        );
        eprintln!(
            "x64 {} (no-LRCPC): {rounds} rounds, forbidden=0",
            scenario.name
        );
    }
    // 显式注入 tso_unaligned_pcs 验证完整 Half-Barrier 路径（LDR+DMB ISHLD / DMB ISH+STR）。
    let scalar_target = host.with_x64_tso(X64TsoMode::ScalarTso);
    for scenario in &SCALAR_TSO[..3] {
        let forbidden = forbidden_observations(scenario, scalar_target, true, rounds);
        assert_eq!(
            forbidden, 0,
            "{} (Half-Barrier DMB ISHLD / DMB ISH) exposed a reordering",
            scenario.name
        );
        eprintln!(
            "x64 {} (Half-Barrier): {rounds} rounds, forbidden=0",
            scenario.name
        );
    }
}
