use super::*;

fn encoding(kind: ShiftKind, width: usize, cl: bool) -> Vec<u8> {
    let opcode = match kind {
        ShiftKind::Left => 0xe0,
        ShiftKind::Right => 0xe8,
        ShiftKind::Arithmetic => 0xf8,
    };
    let mut bytes = if width == 2 {
        vec![0x66]
    } else if width == 8 {
        vec![0x48]
    } else {
        Vec::new()
    };
    bytes.extend(if width == 1 {
        vec![if cl { 0xd2 } else { 0xc0 }, opcode]
    } else {
        vec![if cl { 0xd3 } else { 0xc1 }, opcode]
    });
    bytes
}

#[test]
fn immediate_shifts_cover_width_counts_and_deferred_flags() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for kind in [ShiftKind::Left, ShiftKind::Right, ShiftKind::Arithmetic] {
        for width in [1, 2, 4, 8] {
            for value in VALUES {
                for shift_count in [
                    0,
                    1,
                    2,
                    width as u64 - 1,
                    width as u64,
                    width as u64 + 1,
                    31,
                    32,
                    63,
                    64,
                    255,
                ] {
                    let mut bytes = encoding(kind, width, false);
                    bytes.push(shift_count as u8);
                    let code = fixture.code(PC, &bytes);
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[0] = *value;
                    before.flags = 0xed7;
                    let (result, flags) = shift(kind, *value, shift_count, width, before.flags);
                    let mut expected = before.clone();
                    expected.gpr[0] = result;
                    expected.flags = flags;
                    expected.deferred = [0; 4];
                    expected = finish(expected, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{kind:?} width={width} value={value:#x} count={shift_count}"
                    );
                    assert_eq!(
                        state, expected,
                        "{kind:?} width={width} value={value:#x} count={shift_count}"
                    );
                    count += 1;
                }
            }
        }
    }
    eprintln!("x64 immediate shifts: {count} full Frame cases");
}

#[test]
fn cl_shifts_mask_counts_before_the_zero_check() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [ShiftKind::Left, ShiftKind::Right, ShiftKind::Arithmetic] {
        for width in [1, 2, 4, 8] {
            for shift_count in [0, 1, 31, 32, 33, 63, 64, 65, 255] {
                let bytes = encoding(kind, width, true);
                let code = fixture.code(PC, &bytes);
                let mut before = fixture.state(PC, STACK);
                before.gpr[0] = 0x8000_0000_0000_0001;
                before.gpr[1] = shift_count;
                before.flags = 0xed7;
                let (result, flags) = shift(kind, before.gpr[0], shift_count, width, before.flags);
                let mut expected = before.clone();
                expected.gpr[0] = result;
                expected.flags = flags;
                expected.deferred = [0; 4];
                expected = finish(expected, bytes.len());
                let mut state = before;
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
                assert_eq!(
                    state, expected,
                    "{kind:?} width={width} count={shift_count}"
                );
            }
        }
    }
}

#[test]
fn every_condition_reads_the_shift_record_without_materializing_early() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for kind in [ShiftKind::Left, ShiftKind::Right, ShiftKind::Arithmetic] {
        for width in [1, 2, 4, 8] {
            for shift_count in [
                0,
                1,
                2,
                width as u64 - 1,
                width as u64,
                width as u64 + 1,
                31,
                32,
                63,
                64,
                255,
            ] {
                for condition in 0..16 {
                    let mut bytes = encoding(kind, width, false);
                    bytes.extend([shift_count as u8, 0x0f, 0x90 | condition, 0xc2]);
                    let code = fixture.code(PC, &bytes);
                    for value in VALUES {
                        let mut before = fixture.state(PC, STACK);
                        before.gpr[0] = *value;
                        before.gpr[2] = DATA;
                        before.flags = 0xed7;
                        let (result, flags) = shift(kind, *value, shift_count, width, before.flags);
                        let mut expected = before.clone();
                        expected.gpr[0] = result;
                        expected.gpr[2] = (expected.gpr[2] & !0xff)
                            | u64::from(model::condition(flags, condition));
                        expected.flags = flags;
                        expected.deferred = [0; 4];
                        expected = finish(expected, bytes.len());
                        let mut state = before;
                        assert_eq!(
                            fixture.execute(&code, &mut state),
                            Stop::Boundary(ExitKind::Fallthrough),
                            "{kind:?} width={width} value={value:#x} count={shift_count} condition={condition}"
                        );
                        assert_eq!(
                            state, expected,
                            "{kind:?} width={width} value={value:#x} count={shift_count} condition={condition}"
                        );
                        count += 1;
                    }
                }
            }
        }
    }
    eprintln!("x64 shift conditions: {count} full Frame cases");
}

#[test]
fn zero_count_preserves_an_incoming_deferred_record() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [ShiftKind::Left, ShiftKind::Right, ShiftKind::Arithmetic] {
        for width in [1, 2, 4, 8] {
            for cl in [false, true] {
                let mut bytes = encoding(kind, width, cl);
                if !cl {
                    bytes.push(64);
                }
                let code = fixture.code(PC, &bytes);
                let mut before = fixture.state(PC, STACK);
                before.gpr[0] = DATA;
                before.gpr[1] = 64;
                before.flags = 0x202;
                before.deferred = [
                    0,
                    1,
                    u64::from(u32::MAX),
                    crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
                ];
                let mut expected = before.clone();
                expected.materialize_flags().unwrap();
                if width == 4 {
                    // 32 位寄存器目的即使计数为零也清高半部。
                    expected.gpr[0] &= 0xffff_ffff;
                }
                expected = finish(expected, bytes.len());
                let mut state = before;
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough),
                    "{kind:?} width={width} cl={cl}"
                );
                assert_eq!(state, expected, "{kind:?} width={width} cl={cl}");
            }
        }
    }
}
