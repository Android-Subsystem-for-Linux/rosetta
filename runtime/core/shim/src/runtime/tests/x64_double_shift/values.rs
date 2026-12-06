use super::*;

#[test]
fn register_double_shifts_cover_width_counts_and_source_bits() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [DoubleShiftKind::Left, DoubleShiftKind::Right] {
        for width in [2, 4, 8] {
            let bytes = encoding(kind, width, false, None);
            let code = fixture.code(PC, &bytes);
            for left in VALUES {
                for count in [0, 1, 2, 7, 15, 16, 17, 31, 32, 33, 63, 64, 255] {
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[3] = *left;
                    before.gpr[0] = 0xdead_beef;
                    before.gpr[1] = count;
                    before.flags = 0xed7;
                    let (result, flags) =
                        double_shift(kind, width, *left, before.gpr[0], count, before.flags);
                    let mut after = before.clone();
                    after.gpr[3] = result;
                    after.flags = flags;
                    after.deferred = [0; 4];
                    after = finish(after, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{kind:?} width={width} left={left:#x} count={count}"
                    );
                    assert_eq!(
                        state, after,
                        "{kind:?} width={width} left={left:#x} count={count}"
                    );
                }
            }
        }
    }
}

#[test]
fn immediate_forms_and_count_size_use_the_real_source() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [DoubleShiftKind::Left, DoubleShiftKind::Right] {
        for width in [2, 4, 8] {
            for count in [1, width as u8 * 8, width as u8 * 8 + 1] {
                let bytes = encoding(kind, width, false, Some(count));
                let code = fixture.code(PC, &bytes);
                let mut before = fixture.state(PC, STACK);
                before.gpr[3] = 0x8000_0000_0000_0001;
                before.gpr[0] = 0x8000_0000_0000_0001;
                before.flags = 0xed7;
                let (result, flags) = double_shift(
                    kind,
                    width,
                    before.gpr[3],
                    before.gpr[0],
                    u64::from(count),
                    before.flags,
                );
                let mut after = before.clone();
                after.gpr[3] = result;
                after.flags = flags;
                after.deferred = [0; 4];
                after = finish(after, bytes.len());
                let mut state = before;
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
                assert_eq!(state, after, "{kind:?} width={width} count={count}");
            }
        }
    }
}

#[test]
fn every_condition_observes_the_double_shift_record() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [DoubleShiftKind::Left, DoubleShiftKind::Right] {
        for width in [2, 4, 8] {
            for condition_code in 0u8..16 {
                let mut bytes = encoding(kind, width, false, None);
                bytes.extend([0x0f, 0x90 | condition_code, 0xc2]);
                let code = fixture.code(PC, &bytes);
                for count in [1, 2, 16, 31, 63] {
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[2] = DATA;
                    before.gpr[3] = 0x8000_0000_0000_0001;
                    before.gpr[0] = 0xdead_beef;
                    before.gpr[1] = count;
                    before.flags = 0xed7;
                    let (result, flags) = double_shift(
                        kind,
                        width,
                        before.gpr[3],
                        before.gpr[0],
                        count,
                        before.flags,
                    );
                    let mut after = before.clone();
                    after.gpr[3] = result;
                    let mut low = after.gpr[2].to_le_bytes();
                    low[0] = u8::from(condition(flags, condition_code));
                    after.gpr[2] = u64::from_le_bytes(low);
                    after.flags = flags;
                    after.deferred = [0; 4];
                    after = finish(after, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough)
                    );
                    assert_eq!(
                        (state.gpr[3], state.gpr[2], state.flags),
                        (after.gpr[3], after.gpr[2], after.flags),
                        "{kind:?} width={width} count={count} condition={condition_code}"
                    );
                    assert_eq!(state, after);
                }
            }
        }
    }
}

#[test]
fn zero_count_preserves_an_incoming_deferred_record() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [DoubleShiftKind::Left, DoubleShiftKind::Right] {
        for width in [2, 4, 8] {
            let bytes = encoding(kind, width, false, None);
            let code = fixture.code(PC, &bytes);
            let mut before = fixture.state(PC, STACK);
            before.gpr[3] = DATA;
            before.gpr[1] = 0;
            before.flags = 0x202;
            before.deferred = [
                0,
                1,
                u64::from(u32::MAX),
                crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
            ];
            let mut after = before.clone();
            after.materialize_flags().unwrap();
            if width == 4 {
                // 32 位寄存器目的即使计数为零也清高半部。
                after.gpr[3] &= 0xffff_ffff;
            }
            after = finish(after, bytes.len());
            let mut state = before;
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(state, after);
        }
    }
}
