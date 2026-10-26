use super::*;

#[test]
fn packed_integer_and_logic_cover_all_registers_aliases_lane_overflow_and_full_frame() {
    let mut fixture = Fixture::new(CAPACITY);
    for case in OperationCase::all() {
        for destination in 0..16 {
            for source in [destination, (destination + 7) % 16] {
                let bytes = encoding(case.prefix, case.opcode, destination, source, false, false);
                let code = fixture.code(PC, &bytes);
                for (a, b) in [
                    (vector(0, 0x17), vector(1, 0x80)),
                    ([0xff; 16], [1; 16]),
                    ([0; 16], [1; 16]),
                ] {
                    let mut before = state(&fixture);
                    before.q[destination as usize] = a;
                    before.q[source as usize] = b;
                    let mut expected = finish(&before, bytes.len());
                    expected.q[destination as usize] = case
                        .kind
                        .apply(before.q[destination as usize], before.q[source as usize]);
                    let mut actual = before;
                    assert_eq!(
                        fixture.execute(&code, &mut actual),
                        Stop::Boundary(ExitKind::Fallthrough)
                    );
                    assert_eq!(actual, expected, "{case:?} dst={destination} src={source}");
                }
            }
            let bytes = encoding(case.prefix, case.opcode, destination, 3, true, false);
            let code = fixture.code(PC, &bytes);
            let input = vector(7, 0xa1);
            fixture.write_bytes(SLOT as usize, &input);
            let before = state(&fixture);
            let mut expected = finish(&before, bytes.len());
            expected.q[destination as usize] =
                case.kind.apply(before.q[destination as usize], input);
            let memory = fixture.bytes();
            let mut actual = before;
            assert_eq!(
                fixture.execute(&code, &mut actual),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(actual, expected, "{case:?} mem dst={destination}");
            assert_eq!(fixture.bytes(), memory);
        }
    }
}

#[test]
fn vector_moves_cover_all_registers_loads_stores_and_unchanged_neighbors() {
    let mut fixture = Fixture::new(CAPACITY);
    for (prefix, load, store, aligned) in [
        (Some(0x66), 0x6f, 0x7f, true),
        (Some(0xf3), 0x6f, 0x7f, false),
        (None, 0x28, 0x29, true),
        (None, 0x10, 0x11, false),
        (Some(0x66), 0x28, 0x29, true),
        (Some(0x66), 0x10, 0x11, false),
    ] {
        for destination in 0..16 {
            for source in [destination, (destination + 5) % 16] {
                let bytes = encoding(prefix, load, destination, source, false, false);
                let code = fixture.code(PC, &bytes);
                let mut actual = state(&fixture);
                let mut expected = finish(&actual, bytes.len());
                expected.q[destination as usize] = actual.q[source as usize];
                assert_eq!(
                    fixture.execute(&code, &mut actual),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
                assert_eq!(actual, expected);
            }
            for store_form in [false, true] {
                let bytes = encoding(
                    prefix,
                    if store_form { store } else { load },
                    destination,
                    3,
                    true,
                    false,
                );
                let code = fixture.code(PC, &bytes);
                for slot in [SLOT, if aligned { SLOT + 16 } else { 0x6000 - 7 }] {
                    let input = vector(3, 0xfd);
                    fixture.write_bytes(slot as usize, &input);
                    let mut actual = state(&fixture);
                    actual.gpr[3] = slot;
                    let mut expected = finish(&actual, bytes.len());
                    let mut memory = fixture.bytes();
                    if store_form {
                        memory[slot as usize..slot as usize + 16]
                            .copy_from_slice(&actual.q[destination as usize]);
                    } else {
                        expected.q[destination as usize] = input;
                    }
                    assert_eq!(
                        fixture.execute(&code, &mut actual),
                        Stop::Boundary(ExitKind::Fallthrough)
                    );
                    assert_eq!(actual, expected, "{bytes:02x?} slot={slot:#x}");
                    assert_eq!(fixture.bytes(), memory);
                }
            }
        }
    }
}

#[test]
fn movd_and_movq_use_exact_scalar_width_and_clear_only_required_upper_bits() {
    let mut fixture = Fixture::new(CAPACITY);
    for wide in [false, true] {
        let length = if wide { 8 } else { 4 };
        for vector in 0..16 {
            for general in 0..16 {
                for to_general in [false, true] {
                    let bytes = encoding(
                        Some(0x66),
                        if to_general { 0x7e } else { 0x6e },
                        vector,
                        general,
                        false,
                        wide,
                    );
                    let code = fixture.code(PC, &bytes);
                    let mut actual = state(&fixture);
                    let mut expected = finish(&actual, bytes.len());
                    if to_general {
                        let mut value = [0; 8];
                        value[..length].copy_from_slice(&actual.q[vector as usize][..length]);
                        expected.gpr[general as usize] = u64::from_le_bytes(value);
                    } else {
                        expected.q[vector as usize] = [0; 16];
                        expected.q[vector as usize][..length]
                            .copy_from_slice(&actual.gpr[general as usize].to_le_bytes()[..length]);
                    }
                    assert_eq!(
                        fixture.execute(&code, &mut actual),
                        Stop::Boundary(ExitKind::Fallthrough)
                    );
                    assert_eq!(actual, expected, "{bytes:02x?}");
                }
            }
        }
    }
    for opcode in [0x7e, 0xd6] {
        let prefix = if opcode == 0x7e { 0xf3 } else { 0x66 };
        for source in 0..16 {
            for destination in [source, (source + 5) % 16] {
                let (reg, rm) = if opcode == 0x7e {
                    (destination, source)
                } else {
                    (source, destination)
                };
                let bytes = encoding(Some(prefix), opcode, reg, rm, false, false);
                let code = fixture.code(PC, &bytes);
                let mut actual = state(&fixture);
                let mut expected = finish(&actual, bytes.len());
                expected.q[destination as usize] = [0; 16];
                expected.q[destination as usize][..8]
                    .copy_from_slice(&actual.q[source as usize][..8]);
                assert_eq!(
                    fixture.execute(&code, &mut actual),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
                assert_eq!(actual, expected);
            }
        }
    }
}
