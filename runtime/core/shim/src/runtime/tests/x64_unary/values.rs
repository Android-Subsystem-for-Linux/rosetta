use super::*;

#[test]
fn register_unary_covers_values_widths_and_both_carry_inputs() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [
        UnaryKind::Not,
        UnaryKind::Neg,
        UnaryKind::Inc,
        UnaryKind::Dec,
    ] {
        for width in [1, 2, 4, 8] {
            let bytes = encoding(kind, width, false);
            let code = fixture.code(PC, &bytes);
            for value in VALUES {
                for flags in [0xed6, 0xed7] {
                    let (result, expected_flags) = unary(kind, width, *value, flags);
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[3] = *value;
                    before.flags = flags;
                    let mut after = before.clone();
                    write_width(&mut after, 3, result, width);
                    after.flags = expected_flags;
                    after.deferred = [0; 4];
                    after = finish(after, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{kind:?} width={width} value={value:#x} flags={flags:#x}"
                    );
                    assert_eq!(
                        state, after,
                        "{kind:?} width={width} value={value:#x} flags={flags:#x}"
                    );
                }
            }
        }
    }
}

#[test]
fn memory_unary_commits_results_without_changing_other_bytes() {
    let mut fixture = Fixture::new(CAPACITY);
    const SLOT: usize = 0x6000;
    for kind in [
        UnaryKind::Not,
        UnaryKind::Neg,
        UnaryKind::Inc,
        UnaryKind::Dec,
    ] {
        for width in [1, 2, 4, 8] {
            let bytes = encoding(kind, width, true);
            let code = fixture.code(PC, &bytes);
            for value in VALUES {
                for flags in [0xed6, 0xed7] {
                    fixture.write_bytes(SLOT, &value.to_le_bytes()[..width]);
                    let (result, expected_flags) = unary(kind, width, *value, flags);
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[1] = SLOT as u64;
                    before.flags = flags;
                    let mut after = before.clone();
                    after.flags = expected_flags;
                    after.deferred = [0; 4];
                    after = finish(after, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{kind:?} width={width} value={value:#x} flags={flags:#x}"
                    );
                    assert_eq!(state, after);
                    assert_eq!(
                        &fixture.bytes()[SLOT..SLOT + width],
                        &result.to_le_bytes()[..width]
                    );
                }
            }
        }
    }
}

#[test]
fn every_condition_reads_the_correct_unary_record() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for kind in [
        UnaryKind::Not,
        UnaryKind::Neg,
        UnaryKind::Inc,
        UnaryKind::Dec,
    ] {
        for width in [1, 2, 4, 8] {
            for condition_code in 0..16 {
                let mut bytes = encoding(kind, width, false);
                bytes.extend([0x0f, 0x90 | condition_code, 0xc2]);
                let code = fixture.code(PC, &bytes);
                for value in VALUES {
                    for flags in [0xed6, 0xed7] {
                        let (result, expected_flags) = unary(kind, width, *value, flags);
                        let mut before = fixture.state(PC, STACK);
                        before.gpr[2] = DATA;
                        before.gpr[3] = *value;
                        before.flags = flags;
                        let mut after = before.clone();
                        write_width(&mut after, 3, result, width);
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
                            Stop::Boundary(ExitKind::Fallthrough),
                            "{kind:?} width={width} value={value:#x} flags={flags:#x} condition={condition_code}"
                        );
                        assert_eq!(
                            state, after,
                            "{kind:?} width={width} value={value:#x} flags={flags:#x} condition={condition_code}"
                        );
                        count += 1;
                    }
                }
            }
        }
    }
    eprintln!("x64 unary conditions: {count} full Frame cases");
}

#[test]
fn every_jcc_after_a_register_unary_takes_the_architectural_branch() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [UnaryKind::Neg, UnaryKind::Dec] {
        for width in [4, 8] {
            for condition_code in 0..16 {
                // unary rbx；jcc +5；mov edx,1。
                let mut bytes = encoding(kind, width, false);
                bytes.extend([0x70 | condition_code, 0x05, 0xba, 0x01, 0x00, 0x00, 0x00]);
                let code = fixture.code(PC, &bytes);
                for value in VALUES {
                    let (result, expected_flags) = unary(kind, width, *value, 0x202);
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[2] = DATA;
                    before.gpr[3] = *value;
                    before.flags = 0x202;
                    let mut state = before;
                    // 转移目标在源码之后，区域外以 Jump 出口离开。
                    let taken = condition(expected_flags, condition_code);
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(if taken {
                            ExitKind::Jump
                        } else {
                            ExitKind::Fallthrough
                        })
                    );
                    let expected = if taken { DATA } else { 1 };
                    let mut low = state.gpr[3];
                    if width == 4 {
                        low &= u64::from(u32::MAX);
                    }
                    assert_eq!(
                        (state.gpr[2], low),
                        (expected, result),
                        "{kind:?} width={width} value={value:#x} condition={condition_code}"
                    );
                }
            }
        }
    }
}

#[test]
fn inc_dec_capture_carry_from_every_deferred_family_and_from_their_own_record() {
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
    ];
    for kind in [UnaryKind::Inc, UnaryKind::Dec] {
        for record in records {
            let bytes = encoding(kind, 4, false);
            let code = fixture.code(PC, &bytes);
            let mut before = fixture.state(PC, STACK);
            before.gpr[3] = 0;
            before.flags = 0x202;
            before.deferred = record;
            let mut old = before.clone();
            old.materialize_flags().unwrap();
            let (result, flags) = unary(kind, 4, 0, old.flags);
            assert_eq!(flags & 1, 1, "{kind:?} record={record:#x?}");
            let mut after = before.clone();
            write_width(&mut after, 3, result, 4);
            after.flags = flags;
            after.deferred = [0; 4];
            after = finish(after, bytes.len());
            let mut state = before;
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(state, after, "{kind:?} record={record:#x?}");
        }
        for flags in [0xed6, 0xed7] {
            let mut bytes = encoding(kind, 4, false);
            bytes.extend(encoding(kind, 4, false));
            let code = fixture.code(PC, &bytes);
            let mut before = fixture.state(PC, STACK);
            before.gpr[3] = 0;
            before.flags = flags;
            let (first, first_flags) = unary(kind, 4, 0, flags);
            let (result, expected_flags) = unary(kind, 4, first, first_flags);
            assert_eq!(expected_flags & 1, flags & 1, "{kind:?}");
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
            assert_eq!(state, after, "{kind:?} flags={flags:#x}");
        }
    }
}

#[test]
fn chained_inc_dec_keep_the_entry_carry_through_static_records() {
    let mut fixture = Fixture::new(CAPACITY);
    let chains: &[&[(UnaryKind, usize)]] = &[
        &[
            (UnaryKind::Inc, 4),
            (UnaryKind::Inc, 4),
            (UnaryKind::Inc, 4),
        ],
        &[
            (UnaryKind::Dec, 1),
            (UnaryKind::Inc, 8),
            (UnaryKind::Dec, 2),
        ],
        &[
            (UnaryKind::Inc, 2),
            (UnaryKind::Not, 4),
            (UnaryKind::Dec, 1),
        ],
        &[
            (UnaryKind::Neg, 4),
            (UnaryKind::Inc, 4),
            (UnaryKind::Dec, 8),
        ],
    ];
    for chain in chains {
        // SETB DL 读出链末的 CF；NEG 之后的 INC/DEC 必须沿用 NEG 产生的 CF。
        for condition_code in [2u8, 4, 10] {
            let mut bytes = Vec::new();
            for &(kind, width) in *chain {
                bytes.extend(encoding(kind, width, false));
            }
            bytes.extend([0x0f, 0x90 | condition_code, 0xc2]);
            let code = fixture.code(PC, &bytes);
            for value in VALUES {
                for flags in [0xed6, 0xed7] {
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[2] = DATA;
                    before.gpr[3] = *value;
                    before.flags = flags;
                    let mut after = before.clone();
                    for &(kind, width) in *chain {
                        let (result, next) = unary(kind, width, after.gpr[3], after.flags);
                        write_width(&mut after, 3, result, width);
                        after.flags = next;
                    }
                    let taken = condition(after.flags, condition_code);
                    write_width(&mut after, 2, u64::from(taken), 1);
                    after.deferred = [0; 4];
                    after = finish(after, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{chain:?} value={value:#x} flags={flags:#x} condition={condition_code}"
                    );
                    assert_eq!(
                        state, after,
                        "{chain:?} value={value:#x} flags={flags:#x} condition={condition_code}"
                    );
                }
            }
        }
    }
}
