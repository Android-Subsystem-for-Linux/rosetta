//! 普通移位在真实 pipe 通知下只提交一次目的和延迟标志。
use super::*;
use crate::runtime::tests::{interrupt::mask, notice};
use std::sync::atomic::{AtomicU32, Ordering};

const PREP: u32 = crate::runtime::abi::SYSMSG__THREAD_STATE_PREP;
const SLOT: usize = 0x4000;

#[derive(Clone, Copy)]
struct Case {
    name: &'static str,
    bytes: &'static [u8],
    kind: ShiftKind,
    width: usize,
    memory: bool,
}

fn cases() -> [Case; 3] {
    [
        Case {
            name: "register-sar",
            bytes: &[0xc1, 0xf8, 1],
            kind: ShiftKind::Arithmetic,
            width: 4,
            memory: false,
        },
        Case {
            name: "memory-byte-shl",
            bytes: &[0xc0, 0x20, 1],
            kind: ShiftKind::Left,
            width: 1,
            memory: true,
        },
        Case {
            name: "memory-double-sar",
            bytes: &[0x48, 0xc1, 0x38, 1],
            kind: ShiftKind::Arithmetic,
            width: 8,
            memory: true,
        },
    ]
}

fn prepare(fixture: &mut Fixture, case: &Case) -> (Frame, Frame, Vec<u8>, Vec<u8>) {
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = if case.memory { SLOT as u64 } else { DATA };
    before.flags = 0xed7;
    let mut memory = fixture.bytes();
    if case.memory {
        memory[SLOT..SLOT + case.width].copy_from_slice(&DATA.to_le_bytes()[..case.width]);
    }
    fixture.write_bytes(0, &memory);
    let (result, flags) = shift(case.kind, DATA, 1, case.width, before.flags);
    let mut after = before.clone();
    if !case.memory {
        after.gpr[0] = result;
    }
    after.flags = flags;
    after.deferred = [0; 4];
    after = finish(after, case.bytes.len());
    let mut after_memory = memory.clone();
    if case.memory {
        after_memory[SLOT..SLOT + case.width].copy_from_slice(&result.to_le_bytes()[..case.width]);
    }
    (before, after, memory, after_memory)
}

fn check(
    fixture: &Fixture,
    before: &Frame,
    after: &Frame,
    memory: &[u8],
    after_memory: &[u8],
    state: &Frame,
    details: &str,
) -> bool {
    let committed = state.pc == after.pc;
    let mut expected = if committed { after } else { before }.clone();
    assert!(state.exit == expected.exit || state.exit == ExitKind::Fallthrough.encode(0));
    expected.exit = state.exit;
    assert_eq!(state, &expected, "{details}");
    assert_eq!(
        fixture.bytes(),
        if committed { after_memory } else { memory },
        "{details}"
    );
    committed
}

fn reachable(case: &Case, artifact: &Artifact) -> Vec<usize> {
    let mut fixture = Fixture::new(CAPACITY);
    let mut offsets = Vec::new();
    for offset in (0..artifact.code().len()).step_by(4) {
        let (before, after, memory, after_memory) = prepare(&mut fixture, case);
        let mut state = before.clone();
        let code = fixture.publish(artifact.with_trap(offset));
        match fixture.execute(&code, &mut state) {
            Stop::Fault(fault) => {
                assert_eq!(
                    fault.signal(),
                    libc::SIGTRAP,
                    "{} offset={offset}",
                    case.name
                );
                check(
                    &fixture,
                    &before,
                    &after,
                    &memory,
                    &after_memory,
                    &state,
                    &format!("{} offset={offset}", case.name),
                );
                offsets.push(offset);
            }
            Stop::Boundary(ExitKind::Fallthrough) => {}
            other => panic!("{} offset={offset}: {other:?}", case.name),
        }
    }
    assert!(!offsets.is_empty());
    eprintln!("{} notification candidates: {}", case.name, offsets.len());
    offsets
}

#[test]
#[ignore = "Android ptrace: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_shifts::notification --ignored"]
fn real_pipe_notice_at_each_shift_word_keeps_one_complete_commit() {
    if let Some(case) = notice::child_case() {
        let (name, offset) = case.split_once(':').unwrap();
        let case = cases().into_iter().find(|case| case.name == name).unwrap();
        child(case, offset.parse().unwrap());
    }
    for case in cases() {
        let artifact = Fixture::artifact(PC, case.bytes, Fixture::x64_target(false));
        for offset in reachable(&case, &artifact) {
            notice::run(
                module_path!(),
                "real_pipe_notice_at_each_shift_word_keeps_one_complete_commit",
                &format!("{}:{offset}", case.name),
            );
        }
    }
}

fn child(case: Case, offset: usize) -> ! {
    let requested_mask = mask::install();
    let (receiver, mut output) = notice::child_io();
    let mut fixture = Fixture::new(CAPACITY);
    fixture.thread.bind_interrupt(receiver).unwrap();
    mask::verify(requested_mask);
    assert!(!fixture.thread.acknowledge_interrupt().unwrap());
    let code = fixture.publish(Fixture::artifact(
        PC,
        case.bytes,
        Fixture::x64_target(false),
    ));
    let (before, after, memory, after_memory) = prepare(&mut fixture, &case);
    let probe = fixture.code(after.pc, &[0x90]);
    let mut state = before.clone();
    let message = AtomicU32::new(PREP);
    let target = code.mapping.execute.as_ptr() as u64 + code.offset as u64 + offset as u64;
    notice::stop(&mut output, target, &message);
    // SAFETY: All code, window and pipe owners remain live throughout the finite execution.
    assert_eq!(
        unsafe {
            fixture.thread.execute(
                &code,
                &mut state,
                fixture.memory.base(),
                Some(&message),
                None,
            )
        }
        .unwrap(),
        Stop::Interrupted
    );
    let committed = check(
        &fixture,
        &before,
        &after,
        &memory,
        &after_memory,
        &state,
        &format!("{} offset={offset}", case.name),
    );
    assert_eq!(message.load(Ordering::Acquire), PREP);
    pending(&mut fixture, &probe, &mut state, &message);
    if !committed {
        assert_eq!(
            fixture.execute(&code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state, after);
        assert_eq!(fixture.bytes(), after_memory);
    }
    assert_eq!(
        fixture.execute(&probe, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    let mut expected = after;
    expected.pc += 1;
    assert_eq!(state, expected);
    assert_eq!(fixture.bytes(), after_memory);
    drop(fixture);
    notice::finish(&format!(
        "x64 shift {} offset={offset}: commit/pending/ack",
        case.name
    ));
}

fn pending(fixture: &mut Fixture, probe: &Executable, state: &mut Frame, message: &AtomicU32) {
    let mut expected = state.clone();
    expected.pc = probe.artifact().entry();
    // SAFETY: The live pipe has an unacknowledged notice; entry must stop before this NOP.
    assert_eq!(
        unsafe {
            fixture
                .thread
                .execute(probe, state, fixture.memory.base(), Some(message), None)
        }
        .unwrap(),
        Stop::Interrupted
    );
    assert_eq!(state, &expected);
    assert_eq!(message.load(Ordering::Acquire), PREP);
    assert!(fixture.thread.acknowledge_interrupt().unwrap());
    assert!(!fixture.thread.acknowledge_interrupt().unwrap());
}
