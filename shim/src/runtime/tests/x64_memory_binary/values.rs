use super::*;
use crate::runtime::tests::x64_integer::values;

#[test]
fn register_and_memory_directions_cover_all_widths_values_and_neighbors() {
    for lse in [false, true] {
        for bits in [8, 16, 32, 64] {
            for op in OPERATIONS {
                for form in [Form::MemoryLeft, Form::MemoryRight] {
                    let case = Case {
                        op,
                        bits,
                        form,
                        lane: Lane::low(2),
                        lse,
                    };
                    let bytes = case.bytes();
                    let mut fixture = Fixture::new(CAPACITY);
                    let code =
                        fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
                    for slot in [SLOT, SLOT + 1, 0x7000 - 3] {
                        for (name, memory, register) in values(bits) {
                            fixture.write(slot, memory);
                            let before = case.input(&fixture, slot, register);
                            let (after, result) = case.expected(&before, memory, bytes.len());
                            let mut expected_memory = fixture.bytes();
                            let length = usize::from(bits / 8);
                            expected_memory[slot as usize..slot as usize + length]
                                .copy_from_slice(&result.to_le_bytes()[..length]);
                            let mut state = before;
                            assert_eq!(
                                fixture.execute(&code, &mut state),
                                Stop::Boundary(ExitKind::Fallthrough),
                                "{case:?} {name} slot={slot:#x}"
                            );
                            assert_eq!(state, after, "{case:?} {name} slot={slot:#x}");
                            assert_eq!(
                                fixture.bytes(),
                                expected_memory,
                                "{case:?} {name} neighbors"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn memory_immediates_keep_sign_extension_and_high_byte_registers_keep_the_other_lanes() {
    for bits in [8, 16, 32, 64] {
        for op in OPERATIONS {
            for value in [0, 1, 0x7f, 0x80, 0xff, 0x8000_0000, u32::MAX] {
                for short in [false, true] {
                    if short && (bits == 8 || matches!(op, Alu::Test)) {
                        continue;
                    }
                    let case = Case {
                        op,
                        bits,
                        form: Form::Immediate { value, short },
                        lane: Lane::low(2),
                        lse: false,
                    };
                    run_case(case, 0x8000_0000_dead_beef, 7);
                }
            }
        }
    }
    for op in OPERATIONS {
        for lane in [Lane::high(0), Lane::high(1), Lane::high(2)] {
            for form in [Form::MemoryLeft, Form::MemoryRight] {
                run_case(
                    Case {
                        op,
                        bits: 8,
                        form,
                        lane,
                        lse: false,
                    },
                    0x80,
                    0x7f,
                );
            }
        }
    }
}

fn run_case(case: Case, memory: u64, register: u64) {
    let bytes = case.bytes();
    let mut fixture = Fixture::new(CAPACITY);
    let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(case.lse)));
    fixture.write(SLOT, memory);
    let before = case.input(&fixture, SLOT, register);
    let (after, result) = case.expected(&before, memory, bytes.len());
    let mut expected_memory = fixture.bytes();
    let width = usize::from(case.bits / 8);
    expected_memory[SLOT as usize..SLOT as usize + width]
        .copy_from_slice(&result.to_le_bytes()[..width]);
    let mut state = before;
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough),
        "{case:?}"
    );
    assert_eq!(state, after, "{case:?}");
    assert_eq!(fixture.bytes(), expected_memory, "{case:?}");
}
