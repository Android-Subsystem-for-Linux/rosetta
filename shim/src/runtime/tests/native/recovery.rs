use super::*;

/// 调用方产物内出口查表的字节范围：从读叶槽字面量（常数目标）或表根到 BR。
fn exit_lookup(artifact: &Artifact) -> std::ops::Range<u64> {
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
        .position(|&word| word == table || word & 0xff00_001f == 0x5800_0010)
        .unwrap();
    let end = start
        + words[start..]
            .iter()
            .position(|&word| word == 0xd61f_0220)
            .unwrap();
    start as u64 * 4..(end as u64 + 1) * 4
}

#[test]
fn each_exit_lookup_word_recovers_the_committed_call_and_complete_guest_bank() {
    if Fixture::child(
        "recovery::each_exit_lookup_word_recovers_the_committed_call_and_complete_guest_bank",
    ) {
        return;
    }
    let mut fixture = Fixture::new();
    let words = [0x9100_1400, Fixture::branch(CALLER + 4, CALLEE, true)];
    let artifact = fixture.artifact(CALLER, &words);
    fixture.publish(CALLEE, &[0xd503_201f, SVC]);
    let input = fixture.input(CALLER);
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
        // 查表路径不写出口类型；目标与 LR 已提交。
        assert_eq!(actual, committed, "lookup {offset}: complete state");
        captured += 1;
    }
    assert!(
        captured >= 4,
        "every lookup word up to BR must be reachable"
    );
    eprintln!(
        "native exit lookup BRK: captured={captured}; committed target/LR and full GP/SP/Q/TLS/NZCV/FP verified"
    );
    drop(fixture);
    Fixture::complete();
}
