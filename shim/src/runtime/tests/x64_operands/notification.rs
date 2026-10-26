//! 窄寄存器与实际访存阶段的真实 pipe 通知；复用共同硬件断点和子进程生命周期。
use super::*;
use crate::runtime::tests::{interrupt::mask, notice};
use extension::Extension;
use memory::{MemoryCase, Transfer};
use recovery::RegisterCase;
use std::sync::atomic::{AtomicU32, Ordering};

const PREP: u32 = crate::runtime::abi::SYSMSG__THREAD_STATE_PREP;

enum Scenario {
    Register(Box<RegisterCase>),
    Memory(MemoryCase),
}

impl Scenario {
    fn all() -> Vec<Self> {
        let mut cases: Vec<_> = [
            RegisterCase::arithmetic(Alu::Add, 8, Lane::high(0), Lane::low(3), 255, 1),
            RegisterCase::arithmetic(Alu::Sub, 16, Lane::low(0), Lane::low(3), 0x8000, 1),
            RegisterCase::high_move(0, true),
            RegisterCase::extending(
                Extension {
                    from: 8,
                    to: 16,
                    signed: true,
                },
                true,
            ),
            RegisterCase::extending(
                Extension {
                    from: 8,
                    to: 32,
                    signed: false,
                },
                true,
            ),
            RegisterCase::extending(
                Extension {
                    from: 32,
                    to: 64,
                    signed: true,
                },
                false,
            ),
        ]
        .into_iter()
        .map(|case| Self::Register(Box::new(case)))
        .collect();
        cases.extend(
            RegisterCase::materialized()
                .into_iter()
                .map(|case| Self::Register(Box::new(case))),
        );
        cases.extend(
            MemoryCase::all()
                .into_iter()
                .filter(|case| match case.transfer {
                    Transfer::Store { source } => source == Lane::high(0) && case.base == 0,
                    Transfer::Load {
                        destination,
                        extension,
                    } => {
                        destination == Lane::high(0) && case.base == 0
                            || destination == Lane::low(0)
                                && case.base == 0
                                && extension.from == 8
                                && extension.to == 16
                                && extension.signed
                            || destination == Lane::low(15)
                                && case.base == 3
                                && extension.from == 64
                    }
                })
                .map(Self::Memory),
        );
        cases
    }

    fn name(&self) -> &str {
        match self {
            Self::Register(case) => &case.name,
            Self::Memory(case) => &case.name,
        }
    }
    fn bytes(&self) -> &[u8] {
        match self {
            Self::Register(case) => &case.bytes,
            Self::Memory(case) => &case.bytes,
        }
    }

    fn input(&self, memory: &mut Bytes<64>) -> (Frame, Frame) {
        memory.fill(0xc3);
        memory[16..24].copy_from_slice(&0x8877_6655_4433_2280u64.to_le_bytes());
        match self {
            Self::Register(case) => (case.before.clone(), case.expected.clone()),
            Self::Memory(case) => {
                let before = case.input(memory.as_mut_ptr() as u64, 16);
                let value = 0x8877_6655_4433_2280 & (u64::MAX >> (64 - case.from()));
                let expected = case.expected(&before, value);
                (before, expected)
            }
        }
    }

    fn committed(&self, artifact: &Artifact, offset: usize, state: &Frame, after: &Frame) -> bool {
        match self {
            Self::Register(_) => state.pc == after.pc,
            Self::Memory(case) => offset >= case.memory_end(artifact),
        }
    }

    fn check_state(&self, state: &Frame, before: &Frame, after: &Frame, committed: bool) {
        match self {
            Self::Register(case) => case.check(state),
            Self::Memory(_) => assert_frame(state, if committed { after } else { before }, 0),
        }
    }

    fn check_memory(&self, actual: &[u8], original: &[u8], before: &Frame, committed: bool) {
        let mut expected = original.to_vec();
        if committed && let Self::Memory(case) = self {
            case.committed_bytes(before, &mut expected);
        }
        assert_eq!(actual, expected);
    }

    fn reachable(&self, artifact: &Artifact) -> Vec<usize> {
        let mut arena = Arena::new(65536).unwrap();
        let mut thread = ExecutionThread::new().unwrap();
        let mut memory = Bytes([0; 64]);
        let mut offsets = Vec::new();
        for offset in (0..artifact.code().len()).step_by(4) {
            let (before, expected) = self.input(&mut memory);
            let original = memory.to_vec();
            let mut state = before.clone();
            let code = arena.publish(Arc::new(artifact.with_trap(offset))).unwrap();
            // SAFETY: The finite snippet's owned aligned memory and code remain live; only BRK is changed.
            match unsafe { thread.run(&code, &mut state, before.window_base) }.unwrap() {
                Stop::Fault(fault) => {
                    assert_eq!(
                        fault.signal(),
                        libc::SIGTRAP,
                        "{} offset={offset}",
                        self.name()
                    );
                    let committed = self.committed(artifact, offset, &state, &expected);
                    self.check_state(&state, &before, &expected, committed);
                    self.check_memory(&memory, &original, &before, committed);
                    offsets.push(offset);
                }
                Stop::Boundary(ExitKind::Fallthrough) => {
                    self.check_memory(&memory, &original, &before, true);
                }
                stop => panic!("{} offset={offset}: {stop:?}", self.name()),
            }
        }
        offsets
    }
}

#[test]
#[ignore = "Android ptrace: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_operands::notification --ignored"]
fn real_notice_at_each_operand_stage_preserves_full_state_and_single_commit() {
    if let Some(name) = notice::child_case() {
        let (name, offset) = name.rsplit_once(':').unwrap();
        let case = Scenario::all()
            .into_iter()
            .find(|case| case.name() == name)
            .unwrap();
        child(case, offset.parse().unwrap());
    }
    let mut delivered = 0;
    for case in Scenario::all() {
        let artifact = artifact(case.bytes());
        for offset in case.reachable(&artifact) {
            notice::run(
                module_path!(),
                "real_notice_at_each_operand_stage_preserves_full_state_and_single_commit",
                &format!("{}:{offset}", case.name()),
            );
            delivered += 1;
        }
    }
    assert!(delivered > 50);
    eprintln!("x64 operand real pipe notifications delivered={delivered}");
}

fn child(case: Scenario, offset: usize) -> ! {
    let requested = mask::install();
    let (receiver, mut output) = notice::child_io();
    let mut thread = ExecutionThread::new().unwrap();
    thread.bind_interrupt(receiver).unwrap();
    mask::verify(requested);
    assert!(!thread.acknowledge_interrupt().unwrap());
    let artifact = artifact(case.bytes());
    let mut arena = Arena::new(65536).unwrap();
    let code = arena.publish(Arc::new(artifact)).unwrap();
    let probe = arena
        .publish(Arc::new(
            Compiler::compile(
                Source::new(Isa::X64, 0x2000, [0x90].as_slice()).unwrap(),
                target(),
            )
            .unwrap(),
        ))
        .unwrap();
    let mut memory = Bytes([0; 64]);
    let (before, expected) = case.input(&mut memory);
    let original = memory.to_vec();
    let mut state = before.clone();
    let message = AtomicU32::new(PREP);
    let target = code.mapping.execute.as_ptr() as u64 + code.offset as u64 + offset as u64;
    notice::stop(&mut output, target, &message);
    // SAFETY: Code, pipe, message and the aligned memory remain owned during the finite execution.
    assert_eq!(
        unsafe { thread.execute(&code, &mut state, before.window_base, Some(&message), None) }
            .unwrap(),
        Stop::Interrupted
    );
    let committed = case.committed(code.artifact(), offset, &state, &expected);
    case.check_state(&state, &before, &expected, committed);
    case.check_memory(&memory, &original, &before, committed);
    pending(&mut thread, &probe, &mut state, &message);
    if !committed {
        // SAFETY: The input state and original transfer bytes are intact; the finite operation may be retried.
        assert_eq!(
            unsafe { thread.run(&code, &mut state, before.window_base) }.unwrap(),
            Stop::Boundary(ExitKind::Fallthrough)
        );
    }
    // SAFETY: The acknowledged finite NOP performs no guest access.
    assert_eq!(
        unsafe { thread.run(&probe, &mut state, before.window_base) }.unwrap(),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    let mut expected = expected;
    expected.pc = 0x2001;
    let undefined = match &case {
        Scenario::Register(case) => case.undefined,
        Scenario::Memory(_) => 0,
    };
    assert_frame(&state, &expected, undefined);
    case.check_memory(&memory, &original, &before, true);
    drop(thread);
    notice::finish(&format!(
        "operand {} offset={offset}: full Frame/memory/pending/ack",
        case.name()
    ));
}

fn pending(
    thread: &mut ExecutionThread,
    probe: &Executable,
    state: &mut Frame,
    message: &AtomicU32,
) {
    let mut expected = state.clone();
    expected.pc = 0x2000;
    // SAFETY: The pending pipe must stop before this memory-free finite NOP.
    assert_eq!(
        unsafe { thread.execute(probe, state, expected.window_base, Some(message), None) }.unwrap(),
        Stop::Interrupted
    );
    assert_frame(state, &expected, 0);
    assert_eq!(message.load(Ordering::Acquire), PREP);
    assert!(thread.acknowledge_interrupt().unwrap());
    assert!(!thread.acknowledge_interrupt().unwrap());
}
