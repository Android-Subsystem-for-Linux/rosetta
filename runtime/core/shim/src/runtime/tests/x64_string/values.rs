use super::*;
use model::Model;

pub(super) fn initial_for_test(
    fixture: &Fixture,
    repeat: bool,
    address32: bool,
    df: bool,
    count: u64,
) -> (Frame, Model) {
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = DATA;
    before.gpr[1] = if address32 {
        0x1122_3344_0000_0000 | count
    } else {
        count
    };
    before.gpr[6] = if df { SRC + 3 * 8 } else { SRC };
    before.gpr[7] = if df { DST + 3 * 8 } else { DST };
    before.flags = (0xed7 & !0x400) | if df { 0x400 } else { 0 };
    let mut memory = fixture.bytes();
    for (index, byte) in memory.iter_mut().enumerate().skip(SRC as usize).take(64) {
        *byte = index as u8;
    }
    let model = Model {
        rax: before.gpr[0],
        rcx: before.gpr[1],
        rsi: before.gpr[6],
        rdi: before.gpr[7],
        memory,
    };
    let _ = repeat;
    (before, model)
}

#[test]
fn string_operations_cover_width_df_repeat_and_address_size() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [StringKind::Move, StringKind::Store, StringKind::Load] {
        for width in [1, 2, 4, 8] {
            for repeat in [false, true] {
                for address32 in [false, true] {
                    for df in [false, true] {
                        let bytes = encoding(kind, width, repeat, address32);
                        let code = fixture.code(PC, &bytes);
                        for count in [0, 1, 3] {
                            let (before, model) =
                                initial_for_test(&fixture, repeat, address32, df, count);
                            fixture.write_bytes(0, &model.memory);
                            let expected_model =
                                model::run(kind, width, repeat, address32, df, None, model.clone());
                            let mut after = before.clone();
                            after.gpr[0] = expected_model.rax;
                            after.gpr[1] = expected_model.rcx;
                            after.gpr[6] = expected_model.rsi;
                            after.gpr[7] = expected_model.rdi;
                            after = finish(after, bytes.len());
                            let mut state = before;
                            assert_eq!(
                                fixture.execute(&code, &mut state),
                                Stop::Boundary(ExitKind::Fallthrough),
                                "{kind:?} width={width} repeat={repeat} address32={address32} df={df} count={count}"
                            );
                            assert_eq!(
                                state, after,
                                "{kind:?} width={width} repeat={repeat} address32={address32} df={df} count={count}"
                            );
                            assert_eq!(fixture.bytes(), expected_model.memory);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn non_repeat_does_not_change_rcx_and_zero_rep_does_no_memory_access() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [StringKind::Move, StringKind::Store, StringKind::Load] {
        for address32 in [false, true] {
            let plain = encoding(kind, 4, false, address32);
            let code = fixture.code(PC, &plain);
            let (before, model) =
                initial_for_test(&fixture, false, address32, false, 0x1122_3344_0000_0003);
            fixture.write_bytes(0, &model.memory);
            let mut state = before.clone();
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(state.gpr[1], before.gpr[1]);

            let repeated = encoding(kind, 4, true, address32);
            let code = fixture.code(PC, &repeated);
            let (before, model) = initial_for_test(&fixture, true, address32, false, 0);
            fixture.write_bytes(0, &model.memory);
            let original = fixture.bytes();
            let mut state = before.clone();
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(state.gpr[1], before.gpr[1]);
            assert_eq!(state.gpr[6], before.gpr[6]);
            assert_eq!(state.gpr[7], before.gpr[7]);
            assert_eq!(fixture.bytes(), original);
        }
    }
}

#[test]
fn rep_stosb_wide_store_crosses_page_boundary_and_handles_tail() {
    let mut fixture = Fixture::new(CAPACITY);
    let bytes = encoding(StringKind::Store, 1, true, false);
    let code = fixture.code(PC, &bytes);
    for df in [false, true] {
        for (start, count) in [
            (DST + 0x0ff5, 37u64),
            (DST + 0x0ff0, 16),
            (DST + 0x0fe3, 65),
        ] {
            let (mut before, mut model) = initial_for_test(&fixture, true, false, df, count);
            before.gpr[7] = start;
            model.rdi = start;
            fixture.write_bytes(0, &model.memory);
            let expected_model =
                model::run(StringKind::Store, 1, true, false, df, None, model.clone());
            let mut after = before.clone();
            after.gpr[1] = expected_model.rcx;
            after.gpr[7] = expected_model.rdi;
            after = finish(after, bytes.len());
            let mut state = before;
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough),
                "df={df} start={start:#x} count={count}"
            );
            assert_eq!(state, after, "df={df} start={start:#x} count={count}");
            assert_eq!(fixture.bytes(), expected_model.memory);
        }
    }
}
