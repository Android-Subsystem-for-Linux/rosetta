use super::*;

const FLAGS: &[u64] = &[0x202, 0xed6, 0xed7, 0x216, 0x217];

#[test]
fn register_rotates_cover_width_counts_and_old_flags() {
    let mut fixture = Fixture::new(CAPACITY);
    let counts = [0, 1, 2, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 65, 255];
    let mut cases = 0;
    for kind in [
        RotateKind::Left,
        RotateKind::Right,
        RotateKind::CarryLeft,
        RotateKind::CarryRight,
    ] {
        for width in [1, 2, 4, 8] {
            let bytes = encoding(kind, width, false, true, false);
            let code = fixture.code(PC, &bytes);
            for value in VALUES {
                for count in counts {
                    for flags in FLAGS {
                        let mut before = fixture.state(PC, STACK);
                        before.gpr[3] = *value;
                        before.gpr[1] = count;
                        before.flags = *flags;
                        let (result, expected_flags) = rotate(kind, width, *value, count, *flags);
                        let mut after = before.clone();
                        after.gpr[3] = result;
                        after.flags = expected_flags;
                        after.deferred = [0; 4];
                        after = finish(after, bytes.len());
                        let mut state = before;
                        assert_eq!(
                            fixture.execute(&code, &mut state),
                            Stop::Boundary(ExitKind::Fallthrough),
                            "{kind:?} width={width} value={value:#x} count={count} flags={flags:#x}"
                        );
                        assert_eq!(
                            state, after,
                            "{kind:?} width={width} value={value:#x} count={count} flags={flags:#x}"
                        );
                        cases += 1;
                    }
                }
            }
        }
    }
    eprintln!("x64 immediate rotates: {cases} full Frame cases");
}

#[test]
fn cl_and_implicit_one_forms_use_the_real_count() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [
        RotateKind::Left,
        RotateKind::Right,
        RotateKind::CarryLeft,
        RotateKind::CarryRight,
    ] {
        for width in [1, 2, 4, 8] {
            for cl in [false, true] {
                let bytes = encoding(kind, width, false, cl, !cl);
                let code = fixture.code(PC, &bytes);
                for count in [0, 1, 8, 9, 17, 31, 32, 63, 64, 255] {
                    let actual_count = if cl { count } else { 1 };
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[3] = 0x8000_0000_0000_0081;
                    before.gpr[1] = count;
                    before.flags = 0x217;
                    let (result, expected_flags) =
                        rotate(kind, width, before.gpr[3], actual_count, before.flags);
                    let mut after = before.clone();
                    after.gpr[3] = result;
                    after.flags = expected_flags;
                    after.deferred = [0; 4];
                    after = finish(after, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough)
                    );
                    assert_eq!(state, after, "{kind:?} width={width} cl={cl} count={count}");
                }
            }
        }
    }
}

#[test]
fn every_condition_observes_the_rotate_record() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [
        RotateKind::Left,
        RotateKind::Right,
        RotateKind::CarryLeft,
        RotateKind::CarryRight,
    ] {
        for width in [1, 2, 4, 8] {
            for condition_code in 0u8..16 {
                let mut bytes = encoding(kind, width, false, true, false);
                bytes.extend([0x0f, 0x90 | condition_code, 0xc2]);
                let code = fixture.code(PC, &bytes);
                for count in [1u64, 2, 8, 9, 17, 31, 63] {
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[2] = DATA;
                    before.gpr[3] = 0x8000_0000_0000_0081;
                    before.gpr[1] = count;
                    before.flags = 0xed7;
                    let (result, expected_flags) =
                        rotate(kind, width, before.gpr[3], count, before.flags);
                    let mut after = before.clone();
                    after.gpr[3] = result;
                    write_width(
                        &mut after,
                        2,
                        u64::from(condition(expected_flags, condition_code)),
                        1,
                    );
                    after.flags = expected_flags;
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
fn rotate_captures_flags_from_every_older_deferred_family() {
    let mut fixture = Fixture::new(CAPACITY);
    let records = [
        [
            0,
            1,
            u64::from(u32::MAX),
            crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
        ],
        [
            0x80,
            1,
            0,
            crate::ir::ShiftKind::Left.flag_tag(crate::ir::Width::Byte),
        ],
        [
            1,
            0,
            0,
            crate::ir::MultiplyKind::Unsigned.flag_tag(crate::ir::Width::Byte),
        ],
        [
            0,
            0,
            0,
            crate::ir::BitCountKind::Popcount.flag_tag(crate::ir::Width::Word),
        ],
    ];
    for kind in [
        RotateKind::Left,
        RotateKind::Right,
        RotateKind::CarryLeft,
        RotateKind::CarryRight,
    ] {
        for record in records {
            let mut bytes = encoding(kind, 4, false, false, false);
            bytes.push(1);
            let code = fixture.code(PC, &bytes);
            let mut before = fixture.state(PC, STACK);
            before.gpr[3] = 0x8000_0001;
            before.flags = 0x216;
            before.deferred = record;
            let mut old = before.clone();
            old.materialize_flags().unwrap();
            let (result, expected_flags) = rotate(kind, 4, before.gpr[3], 1, old.flags);
            let mut after = before.clone();
            write_width(&mut after, 3, result, 4);
            after.flags = expected_flags;
            after.deferred = [0; 4];
            after = finish(after, bytes.len());
            let mut state = before;
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(
                (state.gpr[3], state.flags),
                (after.gpr[3], after.flags),
                "{kind:?} record={record:#x?}"
            );
            assert_eq!(state, after);
        }
    }
}

#[test]
fn consecutive_rotates_consume_the_previous_record() {
    let mut fixture = Fixture::new(CAPACITY);
    for first in [
        RotateKind::Left,
        RotateKind::Right,
        RotateKind::CarryLeft,
        RotateKind::CarryRight,
    ] {
        for second in [
            RotateKind::Left,
            RotateKind::Right,
            RotateKind::CarryLeft,
            RotateKind::CarryRight,
        ] {
            for width in [1, 2, 4, 8] {
                for (first_count, second_count) in [(1, 0), (1, 1), (2, 1), (8, 1)] {
                    let mut bytes = encoding(first, width, false, false, false);
                    bytes.push(first_count);
                    bytes.extend(encoding(second, width, false, false, false));
                    bytes.push(second_count);
                    let code = fixture.code(PC, &bytes);
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[3] = 0x8000_0000_0000_0081;
                    before.flags = 0xed7;
                    let (middle, middle_flags) = rotate(
                        first,
                        width,
                        before.gpr[3],
                        u64::from(first_count),
                        before.flags,
                    );
                    let (result, expected_flags) =
                        rotate(second, width, middle, u64::from(second_count), middle_flags);
                    let mut after = before.clone();
                    after.gpr[3] = result;
                    after.flags = expected_flags;
                    after.deferred = [0; 4];
                    after = finish(after, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough)
                    );
                    assert_eq!(
                        (state.gpr[3], state.flags),
                        (after.gpr[3], after.flags),
                        "first={first:?} second={second:?} width={width} counts={first_count}/{second_count}"
                    );
                    assert_eq!(state, after);
                }
            }
        }
    }
}

#[test]
fn high_byte_rotates_preserve_the_other_register_bytes() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [
        RotateKind::Left,
        RotateKind::Right,
        RotateKind::CarryLeft,
        RotateKind::CarryRight,
    ] {
        let field = match kind {
            RotateKind::Left => 0,
            RotateKind::Right => 1,
            RotateKind::CarryLeft => 2,
            RotateKind::CarryRight => 3,
        };
        let bytes = [0xc0, (field << 3) | 0xc4, 1];
        let code = fixture.code(PC, &bytes);
        let mut before = fixture.state(PC, STACK);
        before.gpr[0] = 0x1122_3344_5566_8123;
        before.flags = 0xed7;
        let source = (before.gpr[0] >> 8) & 0xff;
        let (result, expected_flags) = rotate(kind, 1, source, 1, before.flags);
        let mut after = before.clone();
        after.gpr[0] = (before.gpr[0] & !0xff00) | ((result & 0xff) << 8);
        after.flags = expected_flags;
        after.deferred = [0; 4];
        after = finish(after, bytes.len());
        let mut state = before;
        assert_eq!(
            fixture.execute(&code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state, after, "{kind:?}");
    }
}

#[test]
fn straight_line_binary_uses_the_native_flag_capture_fast_path() {
    let mut fixture = Fixture::new(CAPACITY);
    // add eax,ebx: 0xffffffff + 1 => CF/ZF/PF/AF=1, SF/OF=0; rcl ebx,1 then uses that CF.
    let bytes = [0x01, 0xd8, 0xc1, 0xd3, 1];
    let code = fixture.code(PC, &bytes);
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = 0xffff_ffff;
    before.gpr[3] = 1;
    before.flags = 0x202;
    let mut after = before.clone();
    after.gpr[0] = 0;
    after.gpr[3] = 3;
    after.flags = 0x256;
    after.deferred = [0; 4];
    after = finish(after, bytes.len());
    let mut state = before;
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state, after);
}
