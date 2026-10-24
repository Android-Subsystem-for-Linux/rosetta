//! MOVS/STOS/LODS 在真实 pipe 通知下只提交一次当前迭代。
use super::*;
use crate::runtime::tests::{interrupt::mask, notice};
use model::Model;
use std::sync::atomic::{AtomicU32, Ordering};

const PREP: u32 = crate::runtime::abi::SYSMSG__THREAD_STATE_PREP;

fn prepare(fixture: &mut Fixture, kind: StringKind) -> (Frame, Frame, Model, Model) {
    let (mut before, model) = values::initial_for_test(fixture, false, false, false, 1);
    before.deferred = [
        0,
        1,
        u64::from(u32::MAX),
        crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
    ];
    let mut old = before.clone();
    old.materialize_flags().unwrap();
    let final_model = model::run(kind, 4, false, false, false, None, model.clone());
    let mut after = before.clone();
    after.flags = old.flags;
    after.deferred = [0; 4];
    after.gpr[0] = final_model.rax;
    after.gpr[1] = final_model.rcx;
    after.gpr[6] = final_model.rsi;
    after.gpr[7] = final_model.rdi;
    after = finish(after, 1);
    (before, after, model, final_model)
}

fn check(
    fixture: &Fixture,
    before: &Frame,
    after: &Frame,
    initial: &Model,
    final_model: &Model,
    state: &Frame,
    details: &str,
) -> bool {
    let committed = state.pc == after.pc;
    let mut expected = if committed { after } else { before }.clone();
    assert!(state.exit == expected.exit || state.exit == ExitKind::Fallthrough.encode(0));
    expected.exit = state.exit;
    assert_eq!(state, &expected, "{details}");
    assert_eq!(
        &fixture.bytes(),
        if committed {
            &final_model.memory
        } else {
            &initial.memory
        },
        "{details}"
    );
    committed
}

fn reachable(kind: StringKind, artifact: &Artifact) -> Vec<usize> {
    let mut fixture = Fixture::new(CAPACITY);
    let mut offsets = Vec::new();
    for (index, offset) in (0..artifact.code().len()).step_by(4).enumerate() {
        if index != 0 && index % 16 == 0 {
            drop(fixture);
            fixture = Fixture::new(CAPACITY);
        }
        let (before, after, initial, final_model) = prepare(&mut fixture, kind);
        fixture.write_bytes(0, &initial.memory);
        let code = fixture.publish(artifact.with_trap(offset));
        let mut state = before.clone();
        match fixture.execute(&code, &mut state) {
            Stop::Fault(fault) => {
                assert_eq!(fault.signal(), libc::SIGTRAP, "{kind:?} offset={offset}");
                check(
                    &fixture,
                    &before,
                    &after,
                    &initial,
                    &final_model,
                    &state,
                    &format!("{kind:?} offset={offset}"),
                );
                offsets.push(offset);
            }
            Stop::Boundary(ExitKind::Fallthrough) => {}
            other => panic!("{kind:?} offset={offset}: {other:?}"),
        }
    }
    assert!(!offsets.is_empty());
    eprintln!("{kind:?} notification candidates: {}", offsets.len());
    offsets
}

#[test]
#[ignore = "Android ptrace: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_string::notification --ignored"]
fn real_pipe_notice_at_each_string_word_keeps_one_complete_commit() {
    if let Some(case) = notice::child_case() {
        let (name, offset) = case.split_once(':').unwrap();
        let kind = match name {
            "move" => StringKind::Move,
            "store" => StringKind::Store,
            "load" => StringKind::Load,
            _ => panic!("unknown string case {name}"),
        };
        child(kind, offset.parse().unwrap());
    }
    for kind in [StringKind::Move, StringKind::Store, StringKind::Load] {
        let bytes = encoding(kind, 4, false, false);
        let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
        for offset in reachable(kind, &artifact) {
            let name = match kind {
                StringKind::Move => "move",
                StringKind::Store => "store",
                StringKind::Load => "load",
            };
            notice::run(
                module_path!(),
                "real_pipe_notice_at_each_string_word_keeps_one_complete_commit",
                &format!("{name}:{offset}"),
            );
        }
    }
}

fn child(kind: StringKind, offset: usize) -> ! {
    let requested_mask = mask::install();
    let (receiver, mut output) = notice::child_io();
    let mut fixture = Fixture::new(CAPACITY);
    fixture.thread.bind_interrupt(receiver).unwrap();
    mask::verify(requested_mask);
    assert!(!fixture.thread.acknowledge_interrupt().unwrap());
    let bytes = encoding(kind, 4, false, false);
    let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(false)));
    let (before, after, initial, final_model) = prepare(&mut fixture, kind);
    fixture.write_bytes(0, &initial.memory);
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
        &initial,
        &final_model,
        &state,
        &format!("{kind:?} offset={offset}"),
    );
    assert_eq!(message.load(Ordering::Acquire), PREP);
    pending(&mut fixture, &probe, &mut state, &message);
    if !committed {
        assert_eq!(
            fixture.execute(&code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state, after);
        assert_eq!(fixture.bytes(), final_model.memory);
    }
    assert_eq!(
        fixture.execute(&probe, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    let mut expected = after;
    expected.pc += 1;
    assert_eq!(state, expected);
    assert_eq!(fixture.bytes(), final_model.memory);
    drop(fixture);
    notice::finish(&format!(
        "x64 string {kind:?} offset={offset}: commit/pending/ack"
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
