use super::*;
use x64_integer::{OPERATIONS, values};

fn lanes(bits: u8) -> Vec<(Lane, Lane)> {
    if bits == 16 {
        return (0..16)
            .map(|index| (Lane::low(index), Lane::low(15 - index)))
            .collect();
    }
    vec![
        (Lane::low(0), Lane::low(3)),
        (Lane::high(0), Lane::low(3)),
        (Lane::low(0), Lane::high(3)),
        (Lane::high(0), Lane::high(3)),
        (Lane::high(1), Lane::high(2)),
        (Lane::high(2), Lane::low(2)),
        (Lane::high(3), Lane::low(2)),
        (Lane::high(0), Lane::high(0)),
        (Lane::high(0), Lane::low(0)),
        (Lane::low(0), Lane::high(0)),
        (Lane::low(4), Lane::low(5)),
        (Lane::low(6), Lane::low(7)),
        (Lane::low(8), Lane::low(15)),
        (Lane::low(15), Lane::low(8)),
    ]
}

#[test]
fn byte_and_half_register_arithmetic_preserves_all_other_lanes_and_defined_flags() {
    let mut thread = ExecutionThread::new().unwrap();
    let mut count = 0;
    for bits in [8, 16] {
        for op in OPERATIONS {
            for (destination, source) in lanes(bits) {
                for reverse in [false, true] {
                    let bytes = op.registers(bits, destination, source, reverse);
                    let code = executable(Isa::X64, &bytes);
                    for (name, left, right) in values(bits) {
                        let mut state = initial();
                        destination.write(&mut state, bits, left);
                        source.write(&mut state, bits, right);
                        let a = destination.read(&state, bits);
                        let b = source.read(&state, bits);
                        let (result, flags) = op.outcome(bits, a, b, state.flags);
                        let mut expected = after(&state, &bytes);
                        if op.writes() {
                            destination.write(&mut expected, bits, result);
                        }
                        expected.flags = flags;
                        // SAFETY: The finite integer snippet uses no guest memory.
                        assert_eq!(
                            unsafe { thread.run(&code, &mut state, 0) }.unwrap(),
                            Stop::Boundary(ExitKind::Fallthrough),
                            "{op:?} bits={bits} {name}"
                        );
                        assert_frame(&state, &expected, op.undefined_flags());
                        count += 1;
                    }
                }
            }
        }
    }
    eprintln!("x64 narrow register ALU: {count} complete-Frame vectors");
}

#[test]
fn narrow_immediates_cover_group_accumulator_and_sign_extended_byte_forms() {
    let mut thread = ExecutionThread::new().unwrap();
    let mut count = 0;
    for bits in [8, 16] {
        for op in OPERATIONS {
            let destinations: Vec<_> = [0, 4, 7, 8, 15]
                .into_iter()
                .map(Lane::low)
                .chain((0..if bits == 8 { 4 } else { 0 }).map(Lane::high))
                .collect();
            for destination in destinations {
                for immediate in [0, 1, 0x7f, 0x80, 0xff, 0xffff] {
                    count +=
                        immediate_case(&mut thread, op, bits, destination, immediate, false, false);
                }
            }
            for immediate in [0, 1, 0x7f, 0x80, 0xff, 0xffff] {
                count +=
                    immediate_case(&mut thread, op, bits, Lane::low(0), immediate, false, true);
            }
            if bits == 16 && !matches!(op, Alu::Test) {
                for destination in [Lane::low(0), Lane::low(4), Lane::low(15)] {
                    for immediate in [0, 1, 0x7f, 0x80, 0xff] {
                        count += immediate_case(
                            &mut thread,
                            op,
                            bits,
                            destination,
                            immediate,
                            true,
                            false,
                        );
                    }
                }
            }
        }
    }
    eprintln!("x64 narrow immediate ALU: {count} complete-Frame vectors");
}

fn immediate_case(
    thread: &mut ExecutionThread,
    op: Alu,
    bits: u8,
    destination: Lane,
    immediate: u16,
    short: bool,
    accumulator: bool,
) -> usize {
    let bytes = op.immediate(bits, destination, u32::from(immediate), short, accumulator);
    let code = executable(Isa::X64, &bytes);
    let right = if short {
        immediate as u8 as i8 as i16 as u16 as u64
    } else if bits == 8 {
        u64::from(immediate as u8)
    } else {
        u64::from(immediate)
    };
    let values = values(bits);
    for (name, left, _) in &values {
        let mut state = initial();
        destination.write(&mut state, bits, *left);
        let (result, flags) = op.outcome(bits, *left, right, state.flags);
        let mut expected = after(&state, &bytes);
        if op.writes() {
            destination.write(&mut expected, bits, result);
        }
        expected.flags = flags;
        // SAFETY: The finite register/immediate fragment has no guest memory accesses.
        assert_eq!(
            unsafe { thread.run(&code, &mut state, 0) }.unwrap(),
            Stop::Boundary(ExitKind::Fallthrough),
            "{op:?} bits={bits} {name} immediate={right:#x}"
        );
        assert_frame(&state, &expected, op.undefined_flags());
    }
    values.len()
}

#[test]
fn narrow_status_feeds_taken_and_untaken_jcc_across_a_cold_entry() {
    let mut thread = ExecutionThread::new().unwrap();
    let branches: Vec<_> = [(0x72, 1), (0x74, 64), (0x78, 128), (0x70, 2048), (0x7a, 4)]
        .into_iter()
        .map(|(opcode, flag)| (flag, executable(Isa::X64, &[opcode, 0x20])))
        .collect();
    for bits in [8, 16] {
        for op in OPERATIONS {
            let destination = if bits == 8 {
                Lane::high(0)
            } else {
                Lane::low(0)
            };
            let bytes = op.registers(bits, destination, Lane::low(3), false);
            let code = executable(Isa::X64, &bytes);
            for (_, left, right) in values(bits) {
                let mut state = initial();
                destination.write(&mut state, bits, left);
                Lane::low(3).write(&mut state, bits, right);
                let (_, flags) = op.outcome(bits, left, right, state.flags);
                // SAFETY: The finite ALU fragment touches no guest memory.
                assert_eq!(
                    unsafe { thread.run(&code, &mut state, 0) }.unwrap(),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
                for (flag, branch) in &branches {
                    let taken = flags & flag != 0;
                    let mut branch_state = state.clone();
                    // SAFETY: The cold Jcc is finite and performs no memory access.
                    assert_eq!(
                        unsafe { thread.run(branch, &mut branch_state, 0) }.unwrap(),
                        Stop::Boundary(if taken {
                            ExitKind::Jump
                        } else {
                            ExitKind::Fallthrough
                        })
                    );
                    assert_eq!(branch_state.pc, if taken { PC + 34 } else { PC + 2 });
                    assert_eq!(
                        branch_state.flags & !op.undefined_flags(),
                        flags & !op.undefined_flags()
                    );
                }
            }
        }
    }
}
