//! 保留寄存器在产物内驻留于空闲 GPR：入口、本体、出口与查表每个原生字都恢复完整
//! guest 现场，衔接到不驻留的产物时 Frame 已是规范值。
use super::*;

const ADD_X27: u32 = 0x9100_077b; // add x27, x27, #1
const ADD_X28: u32 = 0x9100_0b9c; // add x28, x28, #2
const SUM: u32 = 0x8b1c_0362; // add x2, x27, x28：目标只用一次，不驻留

fn words() -> Vec<u32> {
    let mut words = [ADD_X27, ADD_X28].repeat(3);
    words.push(Fixture::branch(CALLER + 24, CALLEE, false));
    words
}

/// 恢复到 guest pc 时应有的现场：前 n 条加法已经提交。
fn expected_at(fixture: &Fixture, input: &Frame, pc: u64) -> Frame {
    let mut expected = input.clone();
    let done = if pc == CALLEE { 6 } else { (pc - CALLER) / 4 };
    expected.gpr[27] += done.div_ceil(2);
    expected.gpr[28] += 2 * (done / 2);
    expected.pc = pc;
    expected.window_base = fixture.base();
    expected
}

#[test]
fn every_resident_artifact_word_recovers_the_complete_guest_bank() {
    if Fixture::child("resident::every_resident_artifact_word_recovers_the_complete_guest_bank") {
        return;
    }
    let mut fixture = Fixture::new();
    let artifact = fixture.artifact(CALLER, &words());
    fixture.publish(CALLEE, &[SUM, SVC]);
    let input = fixture.input(CALLER);
    let mut pcs = std::collections::BTreeSet::new();
    let mut unreachable = 0;
    for offset in (0..artifact.code().len()).step_by(4) {
        let code = fixture.install(artifact.with_trap(offset));
        let mut actual = input.clone();
        let fault = match fixture.execute(&code, &mut actual) {
            Stop::Fault(fault) => fault,
            // 查表命中时未命中尾与冷离场不会执行。
            Stop::Boundary(ExitKind::Syscall) => {
                unreachable += 1;
                continue;
            }
            other => panic!("word {offset}: {other:?}"),
        };
        assert_eq!(fault.signal(), libc::SIGTRAP, "word {offset}");
        // 出口类型只在回 Rust 的冷路径写入，不属于现场比较。
        actual.exit = 0;
        assert_eq!(
            actual,
            expected_at(&fixture, &input, actual.pc),
            "word {offset}"
        );
        pcs.insert(actual.pc);
    }
    assert!(
        pcs.len() >= 7,
        "traps covered entry, body and exit: {pcs:x?}"
    );
    assert!(
        unreachable < artifact.code().len() / 8,
        "unreachable={unreachable}"
    );
    Fixture::complete();
}

#[test]
fn resident_values_reach_a_chained_artifact_through_the_frame() {
    if Fixture::child("resident::resident_values_reach_a_chained_artifact_through_the_frame") {
        return;
    }
    let mut fixture = Fixture::new();
    let caller = fixture.publish(CALLER, &words());
    fixture.publish(CALLEE, &[SUM, SVC]);
    let input = fixture.input(CALLER);
    let mut expected = expected_at(&fixture, &input, CALLEE);
    expected.gpr[2] = expected.gpr[27].wrapping_add(expected.gpr[28]);
    expected.pc = CALLEE + 8;
    expected.exit = ExitKind::Syscall.encode(4);
    let mut actual = input;
    assert_eq!(
        fixture.execute(&caller, &mut actual),
        Stop::Boundary(ExitKind::Syscall)
    );
    assert_eq!(actual, expected);
    Fixture::complete();
}
