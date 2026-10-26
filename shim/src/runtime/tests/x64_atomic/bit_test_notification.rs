//! BT/BTS/BTR/BTC 在真实 pipe 通知下只提交一次，并保留 CF 之外的 RFLAGS。
use super::*;
use crate::ir::BitTestKind;
use crate::runtime::tests::{interrupt::mask, notice};
use bit_test::{OLD, deferred, encoding as bit_test_encoding, expected};
use std::sync::atomic::{AtomicU32, Ordering};

const PREP: u32 = crate::runtime::abi::SYSMSG__THREAD_STATE_PREP;

#[derive(Clone, Copy)]
struct Case {
    name: &'static str,
    kind: BitTestKind,
    memory: bool,
    lse: bool,
    slot: u64,
    width: usize,
    bit: u8,
}

fn cases() -> Vec<Case> {
    [
        ("register-bts", BitTestKind::Set, false, false, SLOT, 4, 3),
        ("memory-btr", BitTestKind::Reset, true, false, SLOT, 4, 3),
        (
            "memory-btc-lse",
            BitTestKind::Complement,
            true,
            true,
            SLOT,
            4,
            3,
        ),
        ("register-bt", BitTestKind::Test, false, false, SLOT, 4, 3),
        (
            "unaligned-bt",
            BitTestKind::Test,
            true,
            false,
            SLOT + 1,
            4,
            3,
        ),
        (
            "unaligned-bts",
            BitTestKind::Set,
            true,
            false,
            SLOT + 1,
            4,
            3,
        ),
        (
            "wide-clear-cf",
            BitTestKind::Set,
            true,
            false,
            SLOT + 1,
            4,
            4,
        ),
        (
            "wide-clear-cf-lse",
            BitTestKind::Set,
            true,
            true,
            SLOT + 1,
            4,
            4,
        ),
        (
            "upper-btc",
            BitTestKind::Complement,
            true,
            false,
            SLOT + 13,
            2,
            4,
        ),
        (
            "upper-btc-lse",
            BitTestKind::Complement,
            true,
            true,
            SLOT + 13,
            2,
            4,
        ),
        (
            "cross-word-btr",
            BitTestKind::Reset,
            true,
            false,
            SLOT + 7,
            8,
            3,
        ),
        (
            "cross-word-btr-lse",
            BitTestKind::Reset,
            true,
            true,
            SLOT + 7,
            8,
            3,
        ),
    ]
    .into_iter()
    .map(|(name, kind, memory, lse, slot, width, bit)| Case {
        name,
        kind,
        memory,
        lse,
        slot,
        width,
        bit,
    })
    .collect()
}

fn encoding(case: &Case) -> Vec<u8> {
    bit_test_encoding(
        case.kind,
        case.width,
        case.memory,
        case.memory && case.kind != BitTestKind::Test,
    )
}

fn prepare(fixture: &mut Fixture, case: &Case) -> (Frame, Frame, Vec<u8>, Vec<u8>) {
    let slot = case.slot;
    if case.memory {
        fixture.write_bytes(slot as usize, &OLD.to_le_bytes()[..case.width]);
    }
    let mut before = fixture.state(PC, STACK);
    before.gpr[2] = u64::from(case.bit);
    before.gpr[3] = if case.memory { slot } else { OLD };
    before.deferred = deferred();
    before.deferred[3] |= 0x3000;
    let bytes = encoding(case);
    let (mut after, result) = expected(
        &before,
        case.kind,
        OLD,
        i64::from(case.bit),
        case.width,
        bytes.len(),
    );
    if !case.memory && case.kind != BitTestKind::Test {
        write_width(&mut after, 3, result, case.width);
    }
    let memory = fixture.bytes();
    let mut after_memory = memory.clone();
    if case.memory {
        after_memory[slot as usize..slot as usize + case.width]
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
        let artifact = Fixture::artifact(PC, &encoding(&case), Fixture::x64_target(case.lse));
        reachable(&case, &artifact);
    }
}

#[test]
#[ignore = "Android ptrace: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_atomic::bit_test_notification --ignored"]
fn real_pipe_notice_at_each_bit_test_word_keeps_one_complete_commit() {
    if let Some(case) = notice::child_case() {
        let (name, offset) = case.split_once(':').unwrap();
        let case = cases().into_iter().find(|case| case.name == name).unwrap();
        child(&case, offset.parse().unwrap());
    }
    for case in cases() {
        let artifact = Fixture::artifact(PC, &encoding(&case), Fixture::x64_target(case.lse));
        for offset in reachable(&case, &artifact) {
            notice::run(
                module_path!(),
                "real_pipe_notice_at_each_bit_test_word_keeps_one_complete_commit",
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
        &encoding(case),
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
        "x64 bit test {} offset={offset}: commit/pending/ack",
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
