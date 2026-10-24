use super::*;

const SLOT: usize = 0x4000;

pub(super) fn encoding(kind: ShiftKind, width: usize, cl: bool) -> Vec<u8> {
    let modrm = match kind {
        ShiftKind::Left => 0x20,
        ShiftKind::Right => 0x28,
        ShiftKind::Arithmetic => 0x38,
    };
    let mut bytes = if width == 2 {
        vec![0x66]
    } else if width == 8 {
        vec![0x48]
    } else {
        Vec::new()
    };
    bytes.extend(if width == 1 {
        vec![if cl { 0xd2 } else { 0xc0 }, modrm]
    } else {
        vec![if cl { 0xd3 } else { 0xc1 }, modrm]
    });
    bytes
}

fn expected(mut before: Frame, flags: u64, length: usize) -> Frame {
    before.flags = flags;
    before.deferred = [0; 4];
    finish(before, length)
}

fn result_bytes(value: u64, width: usize) -> Vec<u8> {
    value.to_le_bytes()[..width].to_vec()
}

#[test]
fn memory_shifts_cover_width_counts_and_deferred_flags() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut memory = fixture.bytes();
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
                let mut bytes = encoding(kind, width, false);
                bytes.push(shift_count as u8);
                let code = fixture.code(PC, &bytes);
                for value in VALUES {
                    memory[SLOT..SLOT + width].copy_from_slice(&result_bytes(*value, width));
                    fixture.write_bytes(SLOT, &result_bytes(*value, width));
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[0] = SLOT as u64;
                    before.flags = 0xed7;
                    let (result, flags) = shift(kind, *value, shift_count, width, before.flags);
                    let after = expected(before.clone(), flags, bytes.len());
                    let mut expected_memory = memory.clone();
                    expected_memory[SLOT..SLOT + width]
                        .copy_from_slice(&result_bytes(result, width));
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{kind:?} width={width} value={value:#x} count={shift_count}"
                    );
                    assert_eq!(
                        state, after,
                        "{kind:?} width={width} value={value:#x} count={shift_count}"
                    );
                    assert_eq!(
                        fixture.bytes(),
                        expected_memory,
                        "{kind:?} width={width} value={value:#x} count={shift_count}"
                    );
                    memory = expected_memory;
                    count += 1;
                }
            }
        }
    }
    eprintln!("x64 memory shifts: {count} full Frame cases");
}

#[test]
fn memory_cl_shifts_mask_counts_without_changing_the_address() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [ShiftKind::Left, ShiftKind::Right, ShiftKind::Arithmetic] {
        for width in [1, 2, 4, 8] {
            let bytes = encoding(kind, width, true);
            let code = fixture.code(PC, &bytes);
            for shift_count in [0, 1, 31, 32, 33, 63, 64, 65, 255] {
                let value = 0x8000_0000_0000_0001;
                fixture.write_bytes(SLOT, &result_bytes(value, width));
                let mut before = fixture.state(PC, STACK);
                before.gpr[0] = SLOT as u64;
                before.gpr[1] = shift_count;
                before.flags = 0xed7;
                let (result, flags) = shift(kind, value, shift_count, width, before.flags);
                let after = expected(before.clone(), flags, bytes.len());
                let mut state = before;
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
                assert_eq!(state, after, "{kind:?} width={width} count={shift_count}");
                assert_eq!(
                    &fixture.bytes()[SLOT..SLOT + width],
                    result_bytes(result, width),
                    "{kind:?} width={width} count={shift_count}"
                );
            }
        }
    }
}

#[test]
fn zero_count_memory_reads_preserve_the_incoming_deferred_record_without_writing() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [ShiftKind::Left, ShiftKind::Right, ShiftKind::Arithmetic] {
        for width in [1, 2, 4, 8] {
            for cl in [false, true] {
                let mut bytes = encoding(kind, width, cl);
                if !cl {
                    bytes.push(64);
                }
                let code = fixture.code(PC, &bytes);
                fixture.write_bytes(SLOT, &result_bytes(DATA, width));
                let mut before = fixture.state(PC, STACK);
                before.gpr[0] = SLOT as u64;
                before.gpr[1] = 64;
                before.flags = 0x202;
                before.deferred = [
                    0,
                    1,
                    u64::from(u32::MAX),
                    crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
                ];
                let mut after = before.clone();
                after.materialize_flags().unwrap();
                after = finish(after, bytes.len());
                let mut state = before;
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
                assert_eq!(state, after, "{kind:?} width={width} cl={cl}");
                assert_eq!(
                    &fixture.bytes()[SLOT..SLOT + width],
                    result_bytes(DATA, width),
                    "{kind:?} width={width} cl={cl}"
                );
            }
        }
    }
}

#[test]
fn every_reachable_memory_shift_word_restores_the_correct_commit_side() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for kind in [ShiftKind::Left, ShiftKind::Right, ShiftKind::Arithmetic] {
        for width in [1, 2, 4, 8] {
            let mut bytes = encoding(kind, width, false);
            bytes.push(1);
            let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
            for offset in (0..artifact.code().len()).step_by(4) {
                fixture.write_bytes(SLOT, &result_bytes(DATA, width));
                let mut before = fixture.state(PC, STACK);
                before.gpr[0] = SLOT as u64;
                before.flags = 0xed7;
                let (result, flags) = shift(kind, DATA, 1, width, before.flags);
                let after = expected(before.clone(), flags, bytes.len());
                let original_memory = fixture.bytes();
                let mut shifted_memory = original_memory.clone();
                shifted_memory[SLOT..SLOT + width].copy_from_slice(&result_bytes(result, width));
                let code = fixture.publish(artifact.with_trap(offset));
                let mut state = before.clone();
                match fixture.execute(&code, &mut state) {
                    Stop::Fault(fault) => {
                        assert_eq!(
                            fault.signal(),
                            libc::SIGTRAP,
                            "{kind:?} width={width} offset={offset}"
                        );
                        let committed = state.pc == after.pc;
                        assert_eq!(
                            &state,
                            if committed { &after } else { &before },
                            "{kind:?} width={width} offset={offset} committed={committed}"
                        );
                        assert_eq!(
                            &fixture.bytes(),
                            if committed {
                                &shifted_memory
                            } else {
                                &original_memory
                            },
                            "{kind:?} width={width} offset={offset} committed={committed}"
                        );
                        captured += 1;
                    }
                    Stop::Boundary(ExitKind::Fallthrough) => {}
                    other => panic!("{kind:?} width={width} offset={offset}: {other:?}"),
                }
            }
        }
    }
    assert!(captured > 0);
    eprintln!("x64 memory shift BRK captured={captured}");
}
