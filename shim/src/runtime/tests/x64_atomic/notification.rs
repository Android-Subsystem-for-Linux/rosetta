//! XADD/CMPXCHG 在真实 pipe 通知下只提交一次内存、寄存器与 RFLAGS。
use super::*;
use crate::runtime::tests::{interrupt::mask, notice};
use model::{cmpxchg, xadd};
use std::sync::atomic::{AtomicU32, Ordering};

const PREP: u32 = crate::runtime::abi::SYSMSG__THREAD_STATE_PREP;
const OLD: u64 = 0x8000_0000_dead_beef;
const SOURCE: u64 = 0x1234_5678_9abc_def0;

struct Case {
    name: &'static str,
    bytes: Vec<u8>,
    xadd: bool,
    memory: bool,
    lse: bool,
    slot: u64,
    width: usize,
    delta: u64,
}

fn cases() -> Vec<Case> {
    [
        ("register-xadd", true, false, false, SLOT, 4, 0, false),
        ("memory-xadd", true, true, false, SLOT, 4, 0, true),
        ("memory-xadd-lse", true, true, true, SLOT, 4, 0, true),
        (
            "memory-cmpxchg-success",
            false,
            true,
            true,
            SLOT,
            4,
            0,
            true,
        ),
        (
            "memory-cmpxchg-failure",
            false,
            true,
            false,
            SLOT,
            4,
            1,
            true,
        ),
        (
            "wide-cmpxchg-success",
            false,
            true,
            false,
            SLOT + 7,
            8,
            0,
            true,
        ),
        (
            "wide-cmpxchg-failure",
            false,
            true,
            false,
            SLOT + 9,
            4,
            1,
            true,
        ),
        (
            "wide-cmpxchg-success-lse",
            false,
            true,
            true,
            SLOT + 7,
            8,
            0,
            true,
        ),
        (
            "wide-cmpxchg-failure-lse",
            false,
            true,
            true,
            SLOT + 9,
            4,
            1,
            true,
        ),
        ("unaligned-xadd", true, true, false, SLOT + 1, 4, 0, true),
        ("wide-xadd-lse", true, true, true, SLOT + 1, 4, 0, true),
        ("upper-half-xadd", true, true, false, SLOT + 13, 2, 0, true),
        (
            "upper-half-xadd-lse",
            true,
            true,
            true,
            SLOT + 13,
            2,
            0,
            true,
        ),
        ("cross-word-xadd", true, true, false, SLOT + 7, 8, 0, true),
        (
            "cross-word-xadd-lse",
            true,
            true,
            true,
            SLOT + 7,
            8,
            0,
            true,
        ),
    ]
    .into_iter()
    .map(
        |(name, xadd, memory, lse, slot, width, delta, locked)| Case {
            name,
            bytes: encoding(xadd, width, memory, locked),
            xadd,
            memory,
            lse,
            slot,
            width,
            delta,
        },
    )
    .collect()
}

fn prepare(fixture: &mut Fixture, case: &Case) -> (Frame, Frame, Vec<u8>, Vec<u8>) {
    if case.memory {
        fixture.write_bytes(case.slot as usize, &OLD.to_le_bytes()[..case.width]);
    }
    let expected = OLD.wrapping_add(case.delta);
    let mask = u64::MAX >> (64 - case.width * 8);
    let matches = expected & mask == OLD & mask;
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = if case.xadd { DATA } else { expected };
    before.gpr[2] = SOURCE;
    before.gpr[3] = if case.memory { case.slot } else { OLD };
    before.flags = 0xed7;
    before.deferred = [
        0,
        1,
        u64::from(u32::MAX),
        crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
    ];
    let mut old = before.clone();
    old.materialize_flags().unwrap();
    let (result, flags) = if case.xadd {
        let (result, flags, _) = xadd(OLD, SOURCE, case.width, old.flags);
        (result, flags)
    } else {
        cmpxchg(expected, OLD, SOURCE, case.width, old.flags)
    };
    let mut after = before.clone();
    if case.xadd {
        write_width(&mut after, 2, OLD, case.width);
    } else if !matches {
        write_width(&mut after, 0, OLD, case.width);
    }
    if !case.memory && (case.xadd || matches) {
        write_width(&mut after, 3, result, case.width);
    }
    after.flags = flags;
    after.deferred = [0; 4];
    after = finish(after, case.bytes.len());
    let memory = fixture.bytes();
    let mut after_memory = memory.clone();
    if case.memory && (case.xadd || matches) {
        after_memory[case.slot as usize..case.slot as usize + case.width]
            .copy_from_slice(&result.to_le_bytes()[..case.width]);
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
    for (index, offset) in (0..artifact.code().len()).step_by(4).enumerate() {
        if index != 0 && index % 16 == 0 {
            drop(fixture);
            fixture = Fixture::new(CAPACITY);
        }
        let (before, after, memory, after_memory) = prepare(&mut fixture, case);
        let code = fixture.publish(artifact.with_trap(offset));
        let mut state = before.clone();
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
fn all_notification_cases_have_complete_word_recovery() {
    for case in cases() {
        let artifact = Fixture::artifact(PC, &case.bytes, Fixture::x64_target(case.lse));
        reachable(&case, &artifact);
    }
}

#[test]
#[ignore = "Android ptrace: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_atomic::notification --ignored"]
fn real_pipe_notice_at_each_atomic_word_keeps_one_complete_commit() {
    if let Some(case) = notice::child_case() {
        let (name, offset) = case.split_once(':').unwrap();
        let case = cases().into_iter().find(|case| case.name == name).unwrap();
        child(&case, offset.parse().unwrap());
    }
    for case in cases() {
        let artifact = Fixture::artifact(PC, &case.bytes, Fixture::x64_target(case.lse));
        for offset in reachable(&case, &artifact) {
            notice::run(
                module_path!(),
                "real_pipe_notice_at_each_atomic_word_keeps_one_complete_commit",
                &format!("{}:{offset}", case.name),
            );
        }
    }
}

fn child(case: &Case, offset: usize) -> ! {
    let requested_mask = mask::install();
    let (receiver, mut output) = notice::child_io();
    let mut fixture = Fixture::new(CAPACITY);
    fixture.thread.bind_interrupt(receiver).unwrap();
    mask::verify(requested_mask);
    assert!(!fixture.thread.acknowledge_interrupt().unwrap());
    let code = fixture.publish(Fixture::artifact(
        PC,
        &case.bytes,
        Fixture::x64_target(case.lse),
    ));
    let (before, after, memory, after_memory) = prepare(&mut fixture, case);
    let probe = fixture.code(after.pc, &[0x90]);
    let mut state = before.clone();
    let message = AtomicU32::new(PREP);
    let target = code.mapping.execute.as_ptr() as u64 + code.offset as u64 + offset as u64;
    notice::stop(&mut output, target, &message);
    // SAFETY: Code, window and pipe owners remain live throughout finite execution.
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
        "x64 atomic {} offset={offset}: commit/pending/ack",
        case.name
    ));
}

fn pending(fixture: &mut Fixture, probe: &Executable, state: &mut Frame, message: &AtomicU32) {
    let mut expected = state.clone();
    expected.pc = probe.artifact().entry();
    // SAFETY: The unacknowledged notice must stop entry before this NOP.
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
