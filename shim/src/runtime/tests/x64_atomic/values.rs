use super::*;
use model::{cmpxchg, xadd};

fn equal_width(left: u64, right: u64, width: usize) -> bool {
    let mask = if width == 8 {
        u64::MAX
    } else {
        (1u64 << (width * 8)) - 1
    };
    left & mask == right & mask
}

#[test]
fn register_xadd_and_cmpxchg_cover_widths_and_old_values() {
    let mut fixture = Fixture::new(CAPACITY);
    for xadd_op in [true, false] {
        for width in [1, 2, 4, 8] {
            let bytes = encoding(xadd_op, width, false, false);
            let code = fixture.code(PC, &bytes);
            for old in [
                0,
                1,
                0x7f,
                0x80,
                0x8000_0000_0000_0000,
                0xdead_beef,
                u64::MAX,
            ] {
                for source in [0, 1, 0x7f, 0xdead_beef, u64::MAX] {
                    for delta in [0, 1, 1u64 << 63] {
                        if xadd_op && delta != 0 {
                            continue;
                        }
                        let expected = old.wrapping_add(delta);
                        let mut before = fixture.state(PC, STACK);
                        before.gpr[0] = expected;
                        before.gpr[2] = source;
                        before.gpr[3] = old;
                        before.flags = 0xed7;
                        let matches = equal_width(expected, old, width);
                        let (result, flags, accumulator) = if xadd_op {
                            let (result, flags, old) = xadd(old, source, width, before.flags);
                            (result, flags, old)
                        } else {
                            let (result, flags) =
                                cmpxchg(expected, old, source, width, before.flags);
                            (result, flags, old)
                        };
                        let mut after = before.clone();
                        if xadd_op {
                            write_width(&mut after, 2, accumulator, width);
                        } else if !matches {
                            write_width(&mut after, 0, accumulator, width);
                        }
                        if xadd_op || matches {
                            write_width(&mut after, 3, result, width);
                        }
                        after.flags = flags;
                        after.deferred = [0; 4];
                        after = finish(after, bytes.len());
                        let mut state = before;
                        assert_eq!(
                            fixture.execute(&code, &mut state),
                            Stop::Boundary(ExitKind::Fallthrough),
                            "xadd={xadd_op} width={width} old={old:#x} source={source:#x} delta={delta:#x}"
                        );
                        assert_eq!(
                            state, after,
                            "xadd={xadd_op} width={width} old={old:#x} source={source:#x} delta={delta:#x}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn memory_atomic_forms_cover_success_failure_and_both_backends() {
    for lse in [false, true] {
        for xadd_op in [true, false] {
            for width in [1, 2, 4, 8] {
                for locked in [false, true] {
                    let bytes = encoding(xadd_op, width, true, locked);
                    let code = Fixture::artifact(PC, &bytes, Fixture::x64_target(lse));
                    let mut fixture = Fixture::new(CAPACITY);
                    let code = fixture.publish(code);
                    for old in [0, 1, 0x7f, 0x80, 0xdead_beef, u64::MAX] {
                        for delta in [0, 1, 1u64 << 63] {
                            if xadd_op && delta != 0 {
                                continue;
                            }
                            let source = 0x1234_5678_9abc_def0;
                            let expected = if xadd_op {
                                DATA
                            } else {
                                old.wrapping_add(delta)
                            };
                            fixture.write(SLOT, old);
                            let mut before = fixture.state(PC, STACK);
                            before.gpr[0] = expected;
                            before.gpr[2] = source;
                            before.gpr[3] = SLOT;
                            before.flags = 0xed7;
                            let matches = equal_width(expected, old, width);
                            let (result, flags, accumulator) = if xadd_op {
                                let (result, flags, old) = xadd(old, source, width, before.flags);
                                (result, flags, old)
                            } else {
                                let (result, flags) =
                                    cmpxchg(expected, old, source, width, before.flags);
                                (result, flags, old)
                            };
                            let mut after = before.clone();
                            if xadd_op {
                                write_width(&mut after, 2, accumulator, width);
                            } else if !matches {
                                write_width(&mut after, 0, accumulator, width);
                            }
                            after.flags = flags;
                            after.deferred = [0; 4];
                            after = finish(after, bytes.len());
                            let mut expected_memory = fixture.bytes();
                            if xadd_op || matches {
                                expected_memory[SLOT as usize..SLOT as usize + width]
                                    .copy_from_slice(&result.to_le_bytes()[..width]);
                            }
                            let mut state = before;
                            assert_eq!(
                                fixture.execute(&code, &mut state),
                                Stop::Boundary(ExitKind::Fallthrough),
                                "lse={lse} xadd={xadd_op} width={width} old={old:#x} delta={delta:#x} locked={locked}"
                            );
                            assert_eq!(
                                state, after,
                                "lse={lse} xadd={xadd_op} width={width} old={old:#x} delta={delta:#x} locked={locked}"
                            );
                            assert_eq!(fixture.bytes(), expected_memory);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn xadd_all_offsets_preserve_neighbor_bytes_and_partial_registers() {
    for lse in [false, true] {
        let mut fixture = Fixture::new(CAPACITY);
        for width in [2, 4, 8] {
            let bytes = encoding(true, width, true, true);
            let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
            for offset in 0..32 {
                let slot = SLOT + offset;
                for old in [0, 0x80ff_7fff_00aa_55ff, u64::MAX] {
                    for source in [1, 0x1234_5678_9abc_def0] {
                        let mut memory = vec![0xa5; CAPACITY];
                        for (index, byte) in memory[SLOT as usize..SLOT as usize + 48]
                            .iter_mut()
                            .enumerate()
                        {
                            *byte = 0x80 ^ (index as u8).wrapping_mul(17);
                        }
                        memory[slot as usize..slot as usize + width]
                            .copy_from_slice(&old.to_le_bytes()[..width]);
                        fixture.write_bytes(0, &memory);
                        let mut actual = fixture.state(PC, STACK);
                        actual.gpr[2] = source;
                        actual.gpr[3] = slot;
                        let (result, flags, previous) = xadd(old, source, width, actual.flags);
                        let mut expected = actual.clone();
                        write_width(&mut expected, 2, previous, width);
                        expected.flags = flags;
                        expected = finish(expected, bytes.len());
                        memory[slot as usize..slot as usize + width]
                            .copy_from_slice(&result.to_le_bytes()[..width]);
                        assert_eq!(
                            fixture.execute(&code, &mut actual),
                            Stop::Boundary(ExitKind::Fallthrough)
                        );
                        assert_eq!(
                            actual, expected,
                            "lse={lse} width={width} offset={offset} old={old:#x} source={source:#x}"
                        );
                        assert_eq!(
                            fixture.bytes(),
                            memory,
                            "neighbor bytes: lse={lse} width={width} offset={offset}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn unaligned_and_cross_page_memory_forms_preserve_neighbors() {
    for lse in [false, true] {
        for xadd_op in [true, false] {
            for width in [2, 4, 8] {
                for delta in [0, 1] {
                    if xadd_op && delta != 0 {
                        continue;
                    }
                    let bytes = encoding(xadd_op, width, true, true);
                    let code = Fixture::artifact(PC, &bytes, Fixture::x64_target(lse));
                    let mut fixture = Fixture::new(CAPACITY);
                    let code = fixture.publish(code);
                    for slot in (0x6100usize..0x6120).chain([0x7000 - width + 1]) {
                        let old = 0x8000_0000_dead_beefu64;
                        let source = 0x1234_5678_9abc_def0;
                        let expected = if xadd_op {
                            DATA
                        } else {
                            old.wrapping_add(delta)
                        };
                        fixture.write_bytes(slot, &old.to_le_bytes()[..width]);
                        let mut before = fixture.state(PC, STACK);
                        before.gpr[0] = expected;
                        before.gpr[2] = source;
                        before.gpr[3] = slot as u64;
                        before.flags = 0xed7;
                        let matches = equal_width(expected, old, width);
                        let (result, flags) = if xadd_op {
                            let (result, flags, _) = xadd(old, source, width, before.flags);
                            (result, flags)
                        } else {
                            cmpxchg(expected, old, source, width, before.flags)
                        };
                        let mut after = before.clone();
                        if xadd_op {
                            write_width(&mut after, 2, old, width);
                        } else if !matches {
                            write_width(&mut after, 0, old, width);
                        }
                        after.flags = flags;
                        after.deferred = [0; 4];
                        after = finish(after, bytes.len());
                        let mut expected_memory = fixture.bytes();
                        if xadd_op || matches {
                            expected_memory[slot..slot + width]
                                .copy_from_slice(&result.to_le_bytes()[..width]);
                        }
                        let mut state = before;
                        assert_eq!(
                            fixture.execute(&code, &mut state),
                            Stop::Boundary(ExitKind::Fallthrough),
                            "lse={lse} xadd={xadd_op} width={width} delta={delta} slot={slot:#x}"
                        );
                        assert_eq!(
                            state, after,
                            "lse={lse} xadd={xadd_op} width={width} delta={delta} slot={slot:#x}"
                        );
                        assert_eq!(fixture.bytes(), expected_memory);
                    }
                }
            }
        }
    }
}
