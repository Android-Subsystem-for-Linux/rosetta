use super::*;
use crate::backend::ExitSlotKind;

/// 调用方产物内出口（常数单字 `B` 槽，或动态目标查表至 `BR x17`）的字节范围。
fn exit_lookup(artifact: &Artifact) -> std::ops::Range<u64> {
    if let Some(slot) = artifact
        .exit_slots()
        .iter()
        .find(|slot| slot.pc == CALLEE && matches!(slot.kind, ExitSlotKind::Branch { .. }))
    {
        let start = u64::from(slot.offset);
        return start..start + 4;
    }
    let lookup = 0xf940_0000 | ((Frame::LOOKUP / 8) << 10) | (28 << 5) | 17;
    let table = 0xf940_0000 | ((Frame::TABLES / 8) << 10) | (28 << 5) | 17;
    let words: Vec<_> = artifact
        .code()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| u32::from_le_bytes(*bytes))
        .collect();
    let start = words
        .iter()
        .position(|&word| word == lookup || word == table)
        .unwrap();
    let end = start
        + words[start..]
            .iter()
            .position(|&word| word == 0xd61f_0220)
            .unwrap();
    start as u64 * 4..(end as u64 + 1) * 4
}

fn verify_exit_recovery(
    fixture: &mut Fixture,
    words: &[u32],
    input: Frame,
    min_captured: usize,
) -> usize {
    let artifact = fixture.artifact(CALLER, words);
    if min_captured > 1 {
        // 动态出口须先预热本线程查找缓存，使内联快路径的 BR x17 同样可达。
        let warm_caller = fixture.install(artifact.clone());
        let mut warm = input.clone();
        assert_eq!(
            fixture.execute(&warm_caller, &mut warm),
            Stop::Boundary(ExitKind::Syscall)
        );
    }
    let mut committed = input.clone();
    committed.gpr[0] += 5;
    committed.gpr[30] = CALLER + 8;
    committed.pc = CALLEE;
    committed.window_base = fixture.base();
    let mut captured = 0;
    for offset in exit_lookup(&artifact).step_by(4) {
        let caller = fixture.install(artifact.with_trap(offset as usize));
        let mut actual = input.clone();
        let Stop::Fault(fault) = fixture.execute(&caller, &mut actual) else {
            panic!("lookup word {offset} must trap")
        };
        assert_eq!(fault.signal(), libc::SIGTRAP, "lookup {offset}");
        assert_eq!(fault.address(), CALLEE);
        assert_eq!(fault.native_pc, Some(caller.code_address() + offset));
        // 出口路径不写出口类型；目标与 LR 已提交。
        assert_eq!(actual, committed, "lookup {offset}: complete state");
        captured += 1;
    }
    assert!(
        captured >= min_captured,
        "every exit word must be reachable: captured={captured} < {min_captured}"
    );
    captured
}

#[test]
fn each_exit_lookup_word_recovers_the_committed_call_and_complete_guest_bank() {
    if Fixture::child(
        "recovery::each_exit_lookup_word_recovers_the_committed_call_and_complete_guest_bank",
    ) {
        return;
    }
    let mut fixture = Fixture::new();
    fixture.publish(CALLEE, &[0xd503_201f, SVC]);
    let constant_input = fixture.input(CALLER);
    let constant = verify_exit_recovery(
        &mut fixture,
        &[0x9100_1400, Fixture::branch(CALLER + 4, CALLEE, true)],
        constant_input,
        1,
    );
    let mut indirect_input = fixture.input(CALLER);
    indirect_input.gpr[1] = CALLEE;
    let indirect = verify_exit_recovery(
        &mut fixture,
        &[0x9100_1400, 0xd63f_0020], // ADD x0, #5; BLR x1
        indirect_input,
        2,
    );
    eprintln!(
        "native exit lookup BRK: constant={constant}, indirect={indirect}; committed target/LR and full GP/SP/Q/TLS/NZCV/FP verified"
    );
    drop(fixture);
    Fixture::complete();
}
