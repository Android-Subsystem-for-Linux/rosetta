use super::*;

#[test]
fn immediate_register_forms_cover_width_values_and_both_carry_inputs() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [CarryBinaryKind::Add, CarryBinaryKind::Subtract] {
        for width in [1, 2, 4, 8] {
            for right in [0, 1, 0x7f, 0x80, 0xffff_ffff] {
                let bytes = immediate_encoding(kind, width, false, right);
                let code = fixture.code(PC, &bytes);
                for left in VALUES {
                    for old_carry in [0, 1] {
                        let mut before = fixture.state(PC, STACK);
                        before.gpr[3] = *left;
                        before.flags = 0xed6 | old_carry;
                        let operand = if width == 8 {
                            (right as i32 as i64) as u64
                        } else {
                            u64::from(right)
                        };
                        let (result, flags) = carry(kind, width, *left, operand, before.flags);
                        let mut after = before.clone();
                        after.gpr[3] = result;
                        after.flags = flags;
                        after.deferred = [0; 4];
                        after = finish(after, bytes.len());
                        let mut state = before;
                        assert_eq!(
                            fixture.execute(&code, &mut state),
                            Stop::Boundary(ExitKind::Fallthrough),
                            "{kind:?} width={width} left={left:#x} right={right:#x} cf={old_carry}"
                        );
                        assert_eq!(
                            state, after,
                            "{kind:?} width={width} left={left:#x} right={right:#x} cf={old_carry}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn register_and_memory_sources_capture_old_operands() {
    let mut fixture = Fixture::new(CAPACITY);
    const SLOT: u64 = 0x5000;
    for kind in [CarryBinaryKind::Add, CarryBinaryKind::Subtract] {
        for width in [1, 2, 4, 8] {
            for memory in [false, true] {
                let mut bytes = match width {
                    2 => vec![0x66],
                    8 => vec![0x48],
                    _ => Vec::new(),
                };
                let opcode = match (kind, memory, width == 1) {
                    (CarryBinaryKind::Add, false, true) => 0x10,
                    (CarryBinaryKind::Add, false, false) => 0x11,
                    (CarryBinaryKind::Add, true, true) => 0x12,
                    (CarryBinaryKind::Add, true, false) => 0x13,
                    (CarryBinaryKind::Subtract, false, true) => 0x18,
                    (CarryBinaryKind::Subtract, false, false) => 0x19,
                    (CarryBinaryKind::Subtract, true, true) => 0x1a,
                    (CarryBinaryKind::Subtract, true, false) => 0x1b,
                };
                bytes.extend([opcode, if memory { 0x03 } else { 0xc3 }]);
                let code = fixture.code(PC, &bytes);
                for old_carry in [0, 1] {
                    let left = 0x8000_0000_0000_007f;
                    let right = 1u64;
                    fixture.write_bytes(SLOT as usize, &right.to_le_bytes()[..width]);
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[0] = if memory { left } else { right };
                    before.gpr[3] = if memory { SLOT } else { left };
                    before.flags = 0xed6 | old_carry;
                    let (result, flags) = carry(kind, width, left, right, before.flags);
                    let mut after = before.clone();
                    if memory {
                        after.gpr[0] = result;
                    } else {
                        after.gpr[3] = result;
                    }
                    after.flags = flags;
                    after.deferred = [0; 4];
                    after = finish(after, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough)
                    );
                    assert_eq!(
                        state, after,
                        "{kind:?} width={width} memory={memory} cf={old_carry}"
                    );
                }
            }
        }
    }
}

#[test]
fn every_condition_observes_the_carry_record() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [CarryBinaryKind::Add, CarryBinaryKind::Subtract] {
        for width in [1, 2, 4, 8] {
            for condition_code in 0u8..16 {
                let mut bytes = immediate_encoding(kind, width, false, 1);
                bytes.extend([0x0f, 0x90 | condition_code, 0xc2]);
                let code = fixture.code(PC, &bytes);
                for old_carry in [0, 1] {
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[2] = DATA;
                    before.gpr[3] = 0x8000_0000_0000_007f;
                    before.flags = 0xed6 | old_carry;
                    let (result, flags) = carry(kind, width, before.gpr[3], 1, before.flags);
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
                        "{kind:?} width={width} cf={old_carry} condition={condition_code}"
                    );
                    assert_eq!(state, after);
                }
            }
        }
    }
}

#[test]
fn carry_capture_works_from_older_deferred_families() {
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
    for kind in [CarryBinaryKind::Add, CarryBinaryKind::Subtract] {
        for record in records {
            let bytes = immediate_encoding(kind, 4, false, 1);
            let code = fixture.code(PC, &bytes);
            let mut before = fixture.state(PC, STACK);
            before.gpr[3] = 0x8000_0001;
            before.flags = 0x202;
            before.deferred = record;
            let mut old = before.clone();
            old.materialize_flags().unwrap();
            let (result, flags) = carry(kind, 4, before.gpr[3], 1, old.flags);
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
fn consecutive_carry_operations_use_the_previous_record_carry() {
    let mut fixture = Fixture::new(CAPACITY);
    for first in [CarryBinaryKind::Add, CarryBinaryKind::Subtract] {
        for second in [CarryBinaryKind::Add, CarryBinaryKind::Subtract] {
            for width in [1, 2, 4, 8] {
                let mut bytes = immediate_encoding(first, width, false, 1);
                bytes.extend(immediate_encoding(second, width, false, 1));
                let code = fixture.code(PC, &bytes);
                for old_carry in [0, 1] {
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[3] = 0x8000_0000_0000_007f;
                    before.flags = 0xed6 | old_carry;
                    let (middle, middle_flags) =
                        carry(first, width, before.gpr[3], 1, before.flags);
                    let (result, flags) = carry(second, width, middle, 1, middle_flags);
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
                    assert_eq!(
                        (state.gpr[3], state.flags),
                        (after.gpr[3], after.flags),
                        "first={first:?} second={second:?} width={width} cf={old_carry}"
                    );
                    assert_eq!(state, after);
                }
            }
        }
    }
}
