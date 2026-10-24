use super::*;
use model::Model;

pub(super) fn initial_for_test(
    fixture: &Fixture,
    kind: CompareStringKind,
    width: usize,
    repeat: Option<CompareRepeat>,
    address32: bool,
    df: bool,
    count: u64,
) -> (Frame, Model) {
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = if kind == CompareStringKind::Scan {
        1
    } else {
        DATA
    };
    before.gpr[1] = if address32 {
        0x1122_3344_0000_0000 | count
    } else {
        count
    };
    before.gpr[6] = if df { SRC + 3 * width as u64 } else { SRC };
    before.gpr[7] = if df { DST + 3 * width as u64 } else { DST };
    before.flags = (0xed7 & !0x400) | if df { 0x400 } else { 0 };
    let mut memory = fixture.bytes();
    for (base, values) in [(SRC, [1u64, 1, 0, 1]), (DST, [1u64, 1, 0, 1])] {
        for (index, value) in values.into_iter().enumerate() {
            let address = base as usize + index * width;
            memory[address..address + width].copy_from_slice(&value.to_le_bytes()[..width]);
        }
    }
    let model = Model {
        rax: before.gpr[0],
        rcx: before.gpr[1],
        rsi: before.gpr[6],
        rdi: before.gpr[7],
        flags: before.flags,
        memory,
    };
    let _ = repeat;
    (before, model)
}

fn expected(before: &Frame, model: &Model, length: usize) -> Frame {
    let mut after = before.clone();
    after.gpr[0] = model.rax;
    after.gpr[1] = model.rcx;
    after.gpr[6] = model.rsi;
    after.gpr[7] = model.rdi;
    after.flags = model.flags;
    after.deferred = [0; 4];
    finish(after, length)
}

#[test]
fn compare_strings_cover_width_repeat_df_and_address_size() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [CompareStringKind::Compare, CompareStringKind::Scan] {
        for width in [1, 2, 4, 8] {
            for repeat in [
                None,
                Some(CompareRepeat::Equal),
                Some(CompareRepeat::NotEqual),
            ] {
                for address32 in [false, true] {
                    for df in [false, true] {
                        let bytes = encoding(kind, width, repeat, address32);
                        let code = fixture.code(PC, &bytes);
                        for count in [0, 1, 3] {
                            let (before, model) = initial_for_test(
                                &fixture, kind, width, repeat, address32, df, count,
                            );
                            fixture.write_bytes(0, &model.memory);
                            let final_model =
                                model::run(kind, width, repeat, address32, df, None, model.clone());
                            let after = expected(&before, &final_model, bytes.len());
                            let mut state = before;
                            assert_eq!(
                                fixture.execute(&code, &mut state),
                                Stop::Boundary(ExitKind::Fallthrough),
                                "{kind:?} width={width} repeat={repeat:?} address32={address32} df={df} count={count}"
                            );
                            assert_eq!(state, after);
                            assert_eq!(fixture.bytes(), final_model.memory);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn zero_count_repeat_preserves_old_deferred_record() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [CompareStringKind::Compare, CompareStringKind::Scan] {
        for repeat in [Some(CompareRepeat::Equal), Some(CompareRepeat::NotEqual)] {
            let bytes = encoding(kind, 4, repeat, false);
            let code = fixture.code(PC, &bytes);
            let (mut before, model) = initial_for_test(&fixture, kind, 4, repeat, false, false, 0);
            before.deferred = [
                0,
                1,
                u64::from(u32::MAX),
                crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
            ];
            let mut old = before.clone();
            old.materialize_flags().unwrap();
            let mut after = before.clone();
            after.flags = old.flags;
            after.deferred = [0; 4];
            after = finish(after, bytes.len());
            fixture.write_bytes(0, &model.memory);
            let mut state = before;
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(state, after);
        }
    }
}
