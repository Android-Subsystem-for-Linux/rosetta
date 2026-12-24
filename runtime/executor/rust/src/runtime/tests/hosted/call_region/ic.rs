use super::*;

#[test]
fn a_later_contexts_real_ic_retires_a_changed_same_page_call_region() {
    if Fixture::child(
        "call_region::ic::a_later_contexts_real_ic_retires_a_changed_same_page_call_region",
    ) {
        return;
    }
    let mut fixture = Fixture::new(CAPACITY);
    let tid = fixture.start();
    fixture.call_region_program(9);
    let mut warm = Fixture::frame(SECOND);
    warm.gpr[0] = 1;
    fixture.call_region_run(&warm, 9);
    fixture.call_region_capture("ic-old");

    const ALIAS: u64 = 0xb000;
    fixture.map(ALIAS, PAGE, RW, 11, 0, false);
    fixture.memory.words(
        CODE_FILE,
        &[
            0xb900_0211, // STR W17,[X16] through actual guest RW alias.
            0xd50b_7b30, // DC CVAU,X16.
            0xd503_3b9f,
            0xd50b_7530, // IC IVAU,X16.
            0xd503_3b9f,
            0xd503_3fdf,
            0x1400_0ffa, // B SECOND from FIRST+24.
        ],
    );
    let mut input = Fixture::frame(FIRST);
    input.gpr[0] = 1;
    input.gpr[16] = ALIAS + 12;
    input.gpr[17] = 0x9100_3421; // ADD X1,X1,#13.
    fixture.call_region_run(&input, 13);
    fixture.call_region_capture("ic-changed");
    let changed = fixture.executor.observed_code();
    fixture.call_region_run(&input, 13);
    assert_eq!(
        fixture.executor.observed_code(),
        changed,
        "unchanged IC must not recompile the call region"
    );
    fixture.executor.close().unwrap();
    fixture.stopped_counts();
    fixture.finish(Some(tid));
    Fixture::complete();
}
