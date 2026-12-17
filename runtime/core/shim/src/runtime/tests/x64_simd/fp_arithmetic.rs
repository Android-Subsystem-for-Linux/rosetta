//! SQRTPS/SQRTPD 的独立位模式、RC、NaN 和异常提交。
use super::*;
use crate::ir::Width;

struct Case {
    name: &'static str,
    input: u64,
    output: [u64; 4],
    invalid: bool,
    precise: bool,
}

fn constant(name: &'static str, input: u64, output: u64, invalid: bool) -> Case {
    Case {
        name,
        input,
        output: [output; 4],
        invalid,
        precise: true,
    }
}

fn cases(double: bool) -> Vec<Case> {
    let mut result = if double {
        vec![
            constant("+0", 0, 0, false),
            constant("-0", 0x8000_0000_0000_0000, 0x8000_0000_0000_0000, false),
            constant("1", 0x3ff0_0000_0000_0000, 0x3ff0_0000_0000_0000, false),
            constant("4", 0x4010_0000_0000_0000, 0x4000_0000_0000_0000, false),
            constant("+inf", 0x7ff0_0000_0000_0000, 0x7ff0_0000_0000_0000, false),
            constant("-2", 0xc000_0000_0000_0000, 0xfff8_0000_0000_0000, true),
            constant("-inf", 0xfff0_0000_0000_0000, 0xfff8_0000_0000_0000, true),
            constant("qnan", 0x7ff8_1234_5678_9abc, 0x7ff8_1234_5678_9abc, false),
            constant("snan", 0x7ff0_1234_5678_9abc, 0x7ff8_1234_5678_9abc, true),
        ]
    } else {
        vec![
            constant("+0", 0, 0, false),
            constant("-0", 0x8000_0000, 0x8000_0000, false),
            constant("1", 0x3f80_0000, 0x3f80_0000, false),
            constant("4", 0x4080_0000, 0x4000_0000, false),
            constant("+inf", 0x7f80_0000, 0x7f80_0000, false),
            constant("-2", 0xc000_0000, 0xffc0_0000, true),
            constant("-inf", 0xff80_0000, 0xffc0_0000, true),
            constant("qnan", 0x7fc1_2345, 0x7fc1_2345, false),
            constant("snan", 0x7f81_2345, 0x7fc1_2345, true),
        ]
    };
    result.push(if double {
        Case {
            name: "sqrt2",
            input: 0x4000_0000_0000_0000,
            output: [
                0x3ff6_a09e_667f_3bcd,
                0x3ff6_a09e_667f_3bcc,
                0x3ff6_a09e_667f_3bcd,
                0x3ff6_a09e_667f_3bcc,
            ],
            invalid: false,
            precise: false,
        }
    } else {
        Case {
            name: "sqrt2",
            input: 0x4000_0000,
            output: [0x3fb5_04f3, 0x3fb5_04f3, 0x3fb5_04f4, 0x3fb5_04f3],
            invalid: false,
            precise: false,
        }
    });
    result
}

fn environment(
    before: &Frame,
    length: usize,
    case: &Case,
    rounding: usize,
    precise: bool,
) -> Frame {
    let mut after = finish(before, length);
    if precise {
        let native_rounding = [0, 2, 1, 3][rounding];
        after.fpcr = (before.fpcr & !0x00c0_0000) | (native_rounding << 22);
        if case.invalid {
            after.mxcsr |= 1;
        }
        if !case.precise {
            after.mxcsr |= 0x20;
        }
    }
    after
}

fn fast_output(value: u64, width: Width, precise: bool) -> u64 {
    let negative_indefinite = if width == Width::Word {
        0xffc0_0000
    } else {
        0xfff8_0000_0000_0000
    };
    if !precise && value == negative_indefinite {
        value & !(1 << (width.bits() - 1))
    } else {
        value
    }
}

fn expected(
    before: &Frame,
    length: usize,
    case: &Case,
    rounding: usize,
    width: Width,
    precise: bool,
) -> Frame {
    let mut after = environment(before, length, case, rounding, precise);
    let output = fast_output(case.output[rounding], width, precise);
    let bytes = usize::from(width.bits() / 8);
    for lane in 0..16 / bytes {
        after.q[3][lane * bytes..(lane + 1) * bytes]
            .copy_from_slice(&output.to_le_bytes()[..bytes]);
    }
    after
}

fn scalar_expected(
    before: &Frame,
    length: usize,
    case: &Case,
    rounding: usize,
    width: Width,
    precise: bool,
) -> Frame {
    let mut after = environment(before, length, case, rounding, precise);
    let output = fast_output(case.output[rounding], width, precise);
    let bytes = usize::from(width.bits() / 8);
    after.q[3][..bytes].copy_from_slice(&output.to_le_bytes()[..bytes]);
    after
}

fn native(mut frame: Frame) -> Frame {
    frame.fpsr &= !0xbf;
    frame
}

fn instruction(double: bool, memory: bool) -> Vec<u8> {
    encoding(
        if double { Some(0x66) } else { None },
        0x51,
        3,
        if memory { 3 } else { 7 },
        memory,
        false,
    )
}

fn scalar_instruction(double: bool, memory: bool, source: u8) -> Vec<u8> {
    encoding(
        Some(if double { 0xf2 } else { 0xf3 }),
        0x51,
        3,
        if memory { 3 } else { source },
        memory,
        false,
    )
}

#[test]
fn sqrt_matches_independent_bit_patterns_and_all_rounding_modes() {
    for double in [false, true] {
        let width = if double { Width::Double } else { Width::Word };
        let bytes = usize::from(width.bits() / 8);
        for case in cases(double) {
            for memory in [false, true] {
                for rounding in 0..4 {
                    for precise in [true, false] {
                        let mut fixture = Fixture::new(CAPACITY);
                        let instruction = instruction(double, memory);
                        let code = fixture.publish(Fixture::artifact(
                            PC,
                            &instruction,
                            target().with_x64_fast_nan(!precise),
                        ));
                        let mut before = state(&fixture);
                        for lane in 0..16 / bytes {
                            before.q[7][lane * bytes..(lane + 1) * bytes]
                                .copy_from_slice(&case.input.to_le_bytes()[..bytes]);
                        }
                        let input = before.q[7];
                        if memory {
                            fixture.write_bytes(SLOT as usize, &input);
                        }
                        before.mxcsr = 0x1f80 | ((rounding as u64) << 13);
                        if !precise {
                            before.fpcr = Fixture::mxcsr_fpcr(before.fpcr, before.mxcsr);
                        }
                        let expected =
                            expected(&before, instruction.len(), &case, rounding, width, precise);
                        let mut actual = before;
                        assert_eq!(
                            fixture.execute(&code, &mut actual),
                            Stop::Boundary(ExitKind::Fallthrough),
                            "{} rounding={rounding} memory={memory} precise={precise}",
                            case.name
                        );
                        assert_eq!(
                            native(actual),
                            native(expected),
                            "{} rounding={rounding} precise={precise}",
                            case.name
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn scalar_sqrt_preserves_high_lanes_and_matches_independent_bit_patterns() {
    for double in [false, true] {
        let width = if double { Width::Double } else { Width::Word };
        let bytes = usize::from(width.bits() / 8);
        for case in cases(double) {
            for memory in [false, true] {
                for source in [3, 7] {
                    if memory && source == 7 {
                        continue;
                    }
                    for rounding in 0..4 {
                        for precise in [true, false] {
                            let mut fixture = Fixture::new(CAPACITY);
                            let instruction = scalar_instruction(double, memory, source);
                            let code = fixture.publish(Fixture::artifact(
                                PC,
                                &instruction,
                                target().with_x64_fast_nan(!precise),
                            ));
                            let mut before = state(&fixture);
                            if memory {
                                fixture
                                    .write_bytes(SLOT as usize, &case.input.to_le_bytes()[..bytes]);
                            } else {
                                before.q[source as usize][..bytes]
                                    .copy_from_slice(&case.input.to_le_bytes()[..bytes]);
                            }
                            before.mxcsr = 0x1f80 | ((rounding as u64) << 13);
                            if !precise {
                                before.fpcr = Fixture::mxcsr_fpcr(before.fpcr, before.mxcsr);
                            }
                            let expected = scalar_expected(
                                &before,
                                instruction.len(),
                                &case,
                                rounding,
                                width,
                                precise,
                            );
                            let mut actual = before;
                            assert_eq!(
                                fixture.execute(&code, &mut actual),
                                Stop::Boundary(ExitKind::Fallthrough),
                                "{} rounding={rounding} memory={memory} source={source} precise={precise}",
                                case.name
                            );
                            assert_eq!(
                                native(actual),
                                native(expected),
                                "{} rounding={rounding} memory={memory} source={source} precise={precise}",
                                case.name
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn scalar_sqrt_memory_is_unaligned_and_reads_only_its_scalar_width() {
    for double in [false, true] {
        let width = if double { Width::Double } else { Width::Word };
        let bytes = usize::from(width.bits() / 8);
        let case = &cases(double)[9];
        let instruction = scalar_instruction(double, true, 3);
        for precise in [true, false] {
            let mut fixture = Fixture::new(CAPACITY);
            let code = fixture.publish(Fixture::artifact(
                PC,
                &instruction,
                target().with_x64_fast_nan(!precise),
            ));
            let slot = 0x6000 - bytes - 1;
            fixture.write_bytes(slot, &case.input.to_le_bytes()[..bytes]);
            fixture
                .memory
                .protect(0x6000, 4096, libc::PROT_NONE)
                .unwrap();
            let mut before = state(&fixture);
            before.gpr[3] = slot as u64;
            let expected = scalar_expected(&before, instruction.len(), case, 0, width, precise);
            let mut actual = before;
            assert_eq!(
                fixture.execute(&code, &mut actual),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(native(actual), native(expected));
        }
    }
}

#[test]
fn unmasked_sqrt_invalid_and_precision_faults_do_not_commit_guest_results() {
    for (case_index, mask, kind, code) in [
        (
            5,
            0x80,
            ExitKind::X64InvalidOperation,
            linux_raw_sys::general::FPE_FLTINV as i32,
        ),
        (
            9,
            0x1000,
            ExitKind::X64InexactResult,
            linux_raw_sys::general::FPE_FLTRES as i32,
        ),
    ] {
        let case = &cases(false)[case_index];
        let mut fixture = Fixture::new(CAPACITY);
        let instruction = instruction(false, false);
        let executable = fixture.publish(Fixture::artifact(
            PC,
            &instruction,
            target().with_x64_fast_nan(false),
        ));
        let mut before = state(&fixture);
        before.q[7][..4].copy_from_slice(&case.input.to_le_bytes()[..4]);
        before.mxcsr &= !mask;
        let mut actual = before.clone();
        let Stop::Fault(fault) = fixture.execute(&executable, &mut actual) else {
            panic!("unmasked SQRT exception did not fault")
        };
        assert_eq!(
            (fault.signal(), fault.code(), fault.address()),
            (libc::SIGFPE, code, PC)
        );
        let mut expected = before;
        expected.fpcr &= !0x00c0_0000;
        expected.exit = kind.encode(instruction.len() as u8);
        assert_eq!(native(actual), native(expected));
    }
}

#[test]
fn sqrt_memory_commit_is_exact() {
    let case = &cases(false)[9];
    let instruction = instruction(false, true);
    for precise in [true, false] {
        let mut fixture = Fixture::new(CAPACITY);
        let artifact = Fixture::artifact(PC, &instruction, target().with_x64_fast_nan(!precise));
        let point = artifact
            .state_points()
            .iter()
            .find(|point| point.memory)
            .unwrap();
        let mut input = [0_u8; 16];
        for lane in 0..4 {
            input[lane * 4..lane * 4 + 4].copy_from_slice(&case.input.to_le_bytes()[..4]);
        }
        fixture.write_bytes(SLOT as usize, &input);
        for (offset, after) in [(point.start, false), (point.end, true)] {
            let code = fixture.publish(artifact.with_trap(offset as usize));
            let before = state(&fixture);
            let mut actual = before.clone();
            let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
                panic!("trap did not fire at {offset}")
            };
            assert_eq!(fault.signal(), libc::SIGTRAP);
            if after {
                assert_eq!(
                    native(actual),
                    native(expected(
                        &before,
                        instruction.len(),
                        case,
                        0,
                        Width::Word,
                        precise,
                    ))
                );
            } else {
                assert_eq!(native(actual), native(before));
            }
        }
    }
}

#[test]
fn scalar_sqrt_memory_commit_preserves_high_lanes_at_either_side() {
    let case = &cases(false)[9];
    let instruction = scalar_instruction(false, true, 3);
    for precise in [true, false] {
        let mut fixture = Fixture::new(CAPACITY);
        let artifact = Fixture::artifact(PC, &instruction, target().with_x64_fast_nan(!precise));
        let point = artifact
            .state_points()
            .iter()
            .find(|point| point.memory)
            .unwrap();
        fixture.write_bytes(SLOT as usize, &case.input.to_le_bytes()[..4]);
        for (offset, after) in [(point.start, false), (point.end, true)] {
            let code = fixture.publish(artifact.with_trap(offset as usize));
            let before = state(&fixture);
            let mut actual = before.clone();
            let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
                panic!("trap did not fire at {offset}")
            };
            assert_eq!(fault.signal(), libc::SIGTRAP);
            if after {
                assert_eq!(
                    native(actual),
                    native(scalar_expected(
                        &before,
                        instruction.len(),
                        case,
                        0,
                        Width::Word,
                        precise,
                    ))
                );
            } else {
                assert_eq!(native(actual), native(before));
            }
        }
    }
}
