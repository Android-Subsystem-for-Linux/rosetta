//! 独占区域的真实分段来源：跨空洞运行，跳过的数据修改不属于代码修改。
use super::*;

#[test]
fn exclusive_region_crosses_an_unmapped_hole_and_keeps_running_after_data_mapping() {
    if Fixture::child(
        "fragmented::exclusive_region_crosses_an_unmapped_hole_and_keeps_running_after_data_mapping",
    ) {
        return;
    }
    let mut fixture = Fixture::new(CAPACITY);
    let tid = fixture.start();
    let entry = FIRST + PAGE - 8;
    let target = 3 * PAGE;
    let jump = 0x1400_0000 | (((target - (entry + 4)) / 4) as u32);
    let retry =
        0x3500_0003 | (((((entry as i64 - (target + 4) as i64) / 4) as u32) & 0x7ffff) << 5);
    fixture
        .memory
        .words(CODE_FILE + PAGE - 8, &[0xc85f_fc02, jump]);
    fixture
        .extra
        .words(0, &[0xc803_fc02, retry, 0x9100_0484, 0xd400_0001]);
    fixture.extra.write(2 * PAGE, 0x37u64);
    fixture.map(target, PAGE, RX, 11, 0, false);
    assert_eq!(
        fixture.request(libc::SYS_mprotect, [2 * PAGE, PAGE, RX as u64, 0, 0, 0]),
        -i64::from(libc::ENOMEM),
        "the intermediate guest page must really be unmapped"
    );
    let mut input = Fixture::frame(entry);
    input.gpr[0] = DATA;
    let mut expected = input.clone();
    expected.gpr[2] = 0x37;
    expected.gpr[3] = 0;
    expected.gpr[4] += 1;
    expected.pc = target + 16;
    for round in 0..6u64 {
        if round == 3 {
            fixture.map(2 * PAGE, PAGE, RW, 11, PAGE, false);
        }
        fixture.extra.write(PAGE, 0xffff_ffff_0000_0000u64 ^ round);
        fixture.enqueue(&input, false);
        assert_eq!(
            fixture.completed(Duration::from_secs(3)),
            SYSMSG__CONTEXT_STATE_SYSCALL_TRAP
        );
        assert_eq!(fixture.read_frame(), expected, "fragment round {round}");
    }
    assert_eq!(fixture.extra.read::<u64>(2 * PAGE), 0x37);
    fixture.executor.close().unwrap();
    fixture.stopped_counts();
    fixture.finish(Some(tid));
    eprintln!(
        "Hosted fragmented source: native LDAXR/STLXR crosses real unmapped page; later RW data mapping/writes preserve exact full Frame and progress; actual publications captured"
    );
    Fixture::complete();
}

#[test]
fn changing_skipped_literal_data_does_not_change_the_instruction_dependency() {
    if Fixture::child(
        "fragmented::changing_skipped_literal_data_does_not_change_the_instruction_dependency",
    ) {
        return;
    }
    let mut fixture = Fixture::new(CAPACITY);
    let tid = fixture.start();
    fixture.memory.words(
        CODE_FILE,
        &[
            0xc85f_fc02, // LDAXR x2,[x0].
            0x1400_0004, // B +20, skipping three actual data words.
            0xffff_ffff,
            0xffff_ffff,
            0xffff_ffff,
            0xc803_fc02, // STLXR w3,x2,[x0].
            0x35ff_ff43, // CBNZ w3,FIRST.
            0xd400_0001,
        ],
    );
    fixture.extra.write(2 * PAGE, 0x51u64);
    let mut input = Fixture::frame(FIRST);
    input.gpr[0] = DATA;
    let mut expected = input.clone();
    expected.gpr[2] = 0x51;
    expected.gpr[3] = 0;
    expected.pc = FIRST + 32;
    for round in 0..6u64 {
        fixture
            .memory
            .write(CODE_FILE + 8, 0xffff_ffff_0000_0000u64 ^ round);
        fixture.enqueue(&input, false);
        assert_eq!(
            fixture.completed(Duration::from_secs(3)),
            SYSMSG__CONTEXT_STATE_SYSCALL_TRAP
        );
        assert_eq!(fixture.read_frame(), expected, "literal round {round}");
    }
    fixture.executor.close().unwrap();
    fixture.stopped_counts();
    fixture.finish(Some(tid));
    eprintln!(
        "Hosted literal data: six real mutations, exact full Frame/native STXR success; instruction-run publications captured to audit no repeated compilation"
    );
    Fixture::complete();
}
