//! 条件写回在真实 pipe 通知下只提交一次。
use super::*;
use crate::runtime::tests::{interrupt::mask, notice};
use std::sync::atomic::{AtomicU32, Ordering};

const PREP: u32 = crate::runtime::abi::SYSMSG__THREAD_STATE_PREP;

struct Case {
    name: &'static str,
    bytes: &'static [u8],
}

fn cases() -> [Case; 3] {
    [
        Case {
            name: "set-register",
            bytes: &[0x0f, 0x94, 0xc0],
        },
        Case {
            name: "set-memory",
            bytes: &[0x0f, 0x94, 0x01],
        },
        Case {
            name: "cmov-memory",
            bytes: &[0x0f, 0x44, 0x01],
        },
    ]
}

fn prepare(fixture: &mut Fixture, case: &Case) -> (Frame, Frame, Vec<u8>) {
    let mut before = fixture.state(PC, STACK);
    before.flags = 0x40;
    before.gpr[0] = DATA;
    before.gpr[1] = 0x4000;
    before.gpr[2] = SOURCE;
    let mut memory = fixture.bytes();
    memory[0x4000..0x4008].copy_from_slice(&SOURCE.to_le_bytes());
    if case.name == "set-memory" {
        memory[0x4000] = 1;
    }
    fixture.write_bytes(0, &memory);
    let mut after = before.clone();
    match case.name {
        "set-register" => write_width(&mut after, 0, 1, 1),
        "cmov-memory" => after.gpr[0] = (SOURCE as u32) as u64,
        _ => {}
    }
    after = finish(after, case.bytes.len());
    (before, after, memory)
}

fn check(
    fixture: &Fixture,
    before: &Frame,
    after: &Frame,
    state: &Frame,
    memory: &[u8],
    details: &str,
) -> bool {
    let committed = state.pc == after.pc;
    recovered(state, if committed { after } else { before }, details);
    assert_eq!(fixture.bytes(), memory, "{details}");
    committed
}

fn reachable(case: &Case, artifact: &Artifact) -> Vec<usize> {
    let mut fixture = Fixture::new(CAPACITY);
    let mut offsets = Vec::new();
    for offset in (0..artifact.code().len()).step_by(4) {
        let (before, after, memory) = prepare(&mut fixture, case);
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
                    &state,
                    &memory,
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
#[ignore = "Android ptrace: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_conditions::notification --ignored"]
fn real_pipe_notice_at_each_condition_word_keeps_one_complete_commit() {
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
                "real_pipe_notice_at_each_condition_word_keeps_one_complete_commit",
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
    let (before, after, memory) = prepare(&mut fixture, &case);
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
        &state,
        &memory,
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
    }
    assert_eq!(
        fixture.execute(&probe, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    let mut expected = after;
    expected.pc += 1;
    assert_eq!(state, expected);
    assert_eq!(fixture.bytes(), memory);
    drop(fixture);
    notice::finish(&format!(
        "x64 condition {} offset={offset}: commit/pending/ack",
        case.name
    ));
}

pub(super) fn pending(
    fixture: &mut Fixture,
    probe: &Executable,
    state: &mut Frame,
    message: &AtomicU32,
) {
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
