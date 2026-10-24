//! 位计数在真实 pipe 通知下只提交一次目的和标志。
use super::*;
use crate::runtime::tests::{interrupt::mask, notice};
use recovery::{Case, cases, check, prepare};
use std::sync::atomic::{AtomicU32, Ordering};

const PREP: u32 = crate::runtime::abi::SYSMSG__THREAD_STATE_PREP;

fn reachable(case: &Case, artifact: &Artifact) -> Vec<usize> {
    let mut fixture = Fixture::new(CAPACITY);
    let mut offsets = Vec::new();
    for offset in (0..artifact.code().len()).step_by(4) {
        let (before, after, memory) = prepare(&mut fixture, case);
        let code = fixture.publish(artifact.with_trap(offset));
        let mut state = before.clone();
        match fixture.execute(&code, &mut state) {
            Stop::Fault(fault) => {
                assert_eq!(
                    fault.signal(),
                    libc::SIGTRAP,
                    "{:?} offset={offset}",
                    case.kind
                );
                check(
                    &fixture,
                    &before,
                    &after,
                    &memory,
                    &state,
                    &format!("{:?} offset={offset}", case.kind),
                );
                offsets.push(offset);
            }
            Stop::Boundary(ExitKind::Fallthrough) => {}
            other => panic!("{:?} offset={offset}: {other:?}", case.kind),
        }
    }
    assert!(!offsets.is_empty());
    eprintln!("{:?} notification candidates: {}", case.kind, offsets.len());
    offsets
}

#[test]
#[ignore = "Android ptrace: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_bitcount::notification --ignored"]
fn real_pipe_notice_at_each_bit_count_word_keeps_one_complete_commit() {
    if let Some(case) = notice::child_case() {
        let (name, offset) = case.split_once(':').unwrap();
        let case = match name {
            "popcount" => cases()
                .into_iter()
                .find(|case| case.kind == BitCountKind::Popcount && case.memory)
                .unwrap(),
            "scan-forward-zero" => cases()
                .into_iter()
                .find(|case| case.kind == BitCountKind::ScanForward && case.source == 0)
                .unwrap(),
            other => panic!("unknown child case {other}"),
        };
        child(case, offset.parse().unwrap());
    }
    for case in cases().into_iter().filter(|case| {
        case.kind == BitCountKind::Popcount && case.memory
            || case.kind == BitCountKind::ScanForward && case.source == 0
    }) {
        let bytes = encoding(case.kind, case.width, case.memory);
        let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
        for offset in reachable(&case, &artifact) {
            let name = if case.source == 0 {
                "scan-forward-zero"
            } else {
                "popcount"
            };
            notice::run(
                module_path!(),
                "real_pipe_notice_at_each_bit_count_word_keeps_one_complete_commit",
                &format!("{name}:{offset}"),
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
    let bytes = encoding(case.kind, case.width, case.memory);
    let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(false)));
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
        &memory,
        &state,
        &format!("{:?} offset={offset}", case.kind),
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
        "x64 bit count {:?} offset={offset}: commit/pending/ack",
        case.kind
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
