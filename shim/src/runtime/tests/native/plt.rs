//! A64 PLT 入口一次发射：每个原生字被打断都恢复到某条 guest 指令之前（x16 为 ADRP 的
//! 页地址、x17 为已读出的 GOT 项），或已跳到 GOT 项指向的目标；GOT 不可读时故障停在 LDR。
use super::*;

const OFFSET: u64 = 0x10;

/// `adrp x16, got; ldr x17, [x16, #0x10]; add x16, x16, #0x10; br x17`，位于 CALLER。
fn plt(got: u64) -> [u32; 4] {
    let pages = (got >> 12) - (CALLER >> 12);
    let adrp = 0x9000_0010 | (((pages & 3) as u32) << 29) | (((pages >> 2) as u32) << 5);
    [adrp, 0xf940_0a11, 0x9100_4210, 0xd61f_0220]
}

fn expected_at(input: &Frame, base: u64, got: u64, pc: u64) -> Frame {
    let mut expected = input.clone();
    if pc != CALLER {
        expected.gpr[16] = got;
    }
    if pc == CALLEE || pc >= CALLER + 8 {
        expected.gpr[17] = CALLEE;
    }
    if pc == CALLEE || pc == CALLER + 12 {
        expected.gpr[16] = got + OFFSET;
    }
    expected.pc = pc;
    expected.window_base = base;
    expected
}

#[test]
fn every_plt_word_recovers_one_guest_instruction_boundary() {
    if Fixture::child("plt::every_plt_word_recovers_one_guest_instruction_boundary") {
        return;
    }
    let mut fixture = Fixture::new();
    let got = 0x8000;
    fixture.words(got + OFFSET, &[CALLEE as u32, 0]);
    let artifact = fixture.artifact(CALLER, &plt(got));
    fixture.publish(CALLEE, &[SVC]);
    let input = fixture.input(CALLER);
    let base = fixture.base();
    let mut pcs = std::collections::BTreeSet::new();
    for offset in (0..artifact.code().len()).step_by(4) {
        let code = fixture.install(artifact.with_trap(offset));
        let mut actual = input.clone();
        match fixture.execute(&code, &mut actual) {
            Stop::Fault(fault) => assert_eq!(fault.signal(), libc::SIGTRAP, "word {offset}"),
            Stop::Boundary(ExitKind::Syscall) => continue,
            other => panic!("word {offset}: {other:?}"),
        }
        actual.exit = 0;
        assert_eq!(
            actual,
            expected_at(&input, base, got, actual.pc),
            "word {offset}"
        );
        pcs.insert(actual.pc);
    }
    // 打断点覆盖 ADRP、LDR、ADD 之前与已转移四种边界；BR 之前没有原生字，ADD 写回
    // x16 后直接是出口查表，那里已按转移恢复。
    assert_eq!(
        pcs.into_iter().collect::<Vec<_>>(),
        [CALLER, CALLER + 4, CALLER + 8, CALLEE]
    );
    Fixture::complete();
}

#[test]
fn an_unreadable_got_faults_at_the_load_with_the_page_in_x16() {
    if Fixture::child("plt::an_unreadable_got_faults_at_the_load_with_the_page_in_x16") {
        return;
    }
    let mut fixture = Fixture::new();
    let got = fixture.space.capacity().unwrap();
    let code = fixture.publish(CALLER, &plt(got));
    let input = fixture.input(CALLER);
    let mut actual = input.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("the GOT outside the mapping must fault");
    };
    assert_eq!(fault.signal(), libc::SIGSEGV);
    assert_eq!(fault.address(), got + OFFSET);
    let mut expected = input;
    expected.gpr[16] = got;
    expected.pc = CALLER + 4;
    expected.window_base = fixture.base();
    actual.exit = 0;
    assert_eq!(actual, expected);
    Fixture::complete();
}
