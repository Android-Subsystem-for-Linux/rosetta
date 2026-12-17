//! 标量与 packed 浮点转整数的独立舍入模型、范围、IE/PE 与精确提交。
use super::*;
use crate::ir::Width;

struct Outcome {
    value: i64,
    invalid: bool,
    precise: bool,
}

fn model(input: f64, rounding: u64, width: Width) -> Outcome {
    let indefinite = if width == Width::Word {
        i64::from(i32::MIN)
    } else {
        i64::MIN
    };
    let invalid = || Outcome {
        value: indefinite,
        invalid: true,
        precise: false,
    };
    const I64_LIMIT: f64 = 9_223_372_036_854_775_808.0;
    if input.is_nan() || !input.is_finite() || input < -I64_LIMIT || input >= I64_LIMIT {
        return invalid();
    }
    let floor = input.floor();
    let rounded = match rounding {
        0 => {
            let fraction = input - floor;
            if fraction < 0.5 || fraction == 0.5 && (floor as i64) & 1 == 0 {
                floor
            } else {
                floor + 1.0
            }
        }
        1 => floor,
        2 => input.ceil(),
        3 => input.trunc(),
        _ => unreachable!("MXCSR rounding mode"),
    };
    let (minimum, maximum) = if width == Width::Word {
        (f64::from(i32::MIN), f64::from(i32::MAX))
    } else {
        (-I64_LIMIT, I64_LIMIT)
    };
    let outside = if width == Width::Word {
        rounded < minimum || rounded > maximum
    } else {
        rounded < minimum || rounded >= maximum
    };
    if outside {
        return invalid();
    }
    Outcome {
        value: rounded as i64,
        invalid: false,
        precise: input == rounded,
    }
}

fn expected(before: &Frame, length: usize, outcome: Outcome, width: Width) -> Frame {
    let mut after = finish(before, length);
    after.gpr[0] = if width == Width::Word {
        u64::from(outcome.value as u32)
    } else {
        outcome.value as u64
    };
    if outcome.invalid {
        after.mxcsr |= 1;
    } else if !outcome.precise {
        after.mxcsr |= 0x20;
    }
    after
}

fn inputs() -> [(&'static str, f64); 22] {
    [
        ("1", 1.0),
        ("1.49", 1.49),
        ("1.5", 1.5),
        ("1.51", 1.51),
        ("2.5", 2.5),
        ("3.5", 3.5),
        ("-1", -1.0),
        ("-1.49", -1.49),
        ("-1.5", -1.5),
        ("-1.51", -1.51),
        ("-0", -0.0),
        ("huge", 1e300),
        ("-huge", -1e300),
        ("+inf", f64::INFINITY),
        ("-inf", f64::NEG_INFINITY),
        ("qnan", f64::from_bits(0x7ff8_1234_5678_9abc)),
        ("i64-min", -9_223_372_036_854_775_808.0),
        ("i64-limit", 9_223_372_036_854_775_808.0),
        ("i32-max+0.4", 2_147_483_647.4),
        ("i32-max+0.5", 2_147_483_647.5),
        ("i32-min-0.4", -2_147_483_648.4),
        ("i32-min-0.5", -2_147_483_648.5),
    ]
}

fn guest(mut frame: Frame) -> Frame {
    // x64 不导出宿主 FPSR 的 IOC/IXC 累计位；其它现场仍必须逐项一致。
    frame.fpsr &= !0x11;
    frame
}

fn instruction(width: Width, memory: bool) -> Vec<u8> {
    conversion_instruction(Width::Double, false, width, memory)
}

fn conversion_instruction(from: Width, truncate: bool, width: Width, memory: bool) -> Vec<u8> {
    encoding(
        Some(if from == Width::Word { 0xf3 } else { 0xf2 }),
        if truncate { 0x2c } else { 0x2d },
        0,
        if memory { 3 } else { 7 },
        memory,
        width == Width::Double,
    )
}

fn packed_instruction(truncate: bool, memory: bool, source: u8) -> Vec<u8> {
    encoding(
        Some(if truncate { 0xf3 } else { 0x66 }),
        0x5b,
        3,
        if memory { 3 } else { source },
        memory,
        false,
    )
}

fn packed_inputs() -> [u32; 16] {
    [
        0x3f80_0000,
        0x3fbe_147b,
        0x3fc0_0000,
        0x4020_0000,
        0x4060_0000,
        0xbfbe_147b,
        0xbfc0_0000,
        0x8000_0000,
        0x7f7f_ffff,
        0x7f80_0000,
        0x7fc1_2345,
        0x7f81_2345,
        0x4eff_ffff,
        0x4f00_0000,
        0xcf00_0000,
        0xcf00_0001,
    ]
}

fn packed_outcomes(bits: [u32; 4], rounding: u64) -> [Outcome; 4] {
    bits.map(|bits| model(f64::from(f32::from_bits(bits)), rounding, Width::Word))
}

fn packed_expected(before: &Frame, length: usize, outcomes: &[Outcome; 4]) -> Frame {
    let mut after = finish(before, length);
    for (lane, outcome) in outcomes.iter().enumerate() {
        after.q[3][lane * 4..lane * 4 + 4].copy_from_slice(&(outcome.value as u32).to_le_bytes());
    }
    if outcomes.iter().any(|outcome| outcome.invalid) {
        after.mxcsr |= 1;
    }
    if outcomes
        .iter()
        .any(|outcome| !outcome.invalid && !outcome.precise)
    {
        after.mxcsr |= 0x20;
    }
    after
}

#[test]
fn integer_results_and_status_match_the_independent_rounding_model() {
    let inputs = inputs();
    for width in [Width::Word, Width::Double] {
        for memory in [false, true] {
            for rounding in 0..4 {
                let mut fixture = Fixture::new(CAPACITY);
                let instruction = instruction(width, memory);
                let code = fixture.precise_round_code(PC, &instruction);
                for &(name, input) in &inputs {
                    let bits = input.to_bits();
                    fixture.write_bytes(SLOT as usize, &bits.to_le_bytes());
                    let mut before = state(&fixture);
                    before.q[7][..8].copy_from_slice(&bits.to_le_bytes());
                    before.mxcsr = 0x1f80 | (rounding << 13);
                    let expected = expected(
                        &before,
                        instruction.len(),
                        model(input, rounding, width),
                        width,
                    );
                    let mut actual = before;
                    assert_eq!(
                        fixture.execute(&code, &mut actual),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{name} width={width:?} rounding={rounding} memory={memory}"
                    );
                    assert_eq!(guest(actual), guest(expected), "{name} rounding={rounding}");
                }
            }
        }
    }
}

#[test]
fn scalar_single_and_truncating_conversions_cover_actual_source_widths() {
    let inputs = inputs();
    for (from, truncate) in [
        (Width::Word, false),
        (Width::Word, true),
        (Width::Double, true),
    ] {
        for width in [Width::Word, Width::Double] {
            for memory in [false, true] {
                for rounding in 0..4 {
                    let instruction = conversion_instruction(from, truncate, width, memory);
                    let mut fixture = Fixture::new(CAPACITY);
                    let code = fixture.precise_round_code(PC, &instruction);
                    for &(name, input) in &inputs {
                        let (raw, model_input, bytes) = if from == Width::Word {
                            let value = input as f32;
                            (u64::from(value.to_bits()), f64::from(value), 4)
                        } else {
                            (input.to_bits(), input, 8)
                        };
                        fixture.write_bytes(SLOT as usize, &raw.to_le_bytes()[..bytes]);
                        let mut before = state(&fixture);
                        before.q[7][..bytes].copy_from_slice(&raw.to_le_bytes()[..bytes]);
                        before.mxcsr = 0x1f80 | (rounding << 13);
                        let expected = expected(
                            &before,
                            instruction.len(),
                            model(model_input, if truncate { 3 } else { rounding }, width),
                            width,
                        );
                        let mut actual = before;
                        assert_eq!(
                            fixture.execute(&code, &mut actual),
                            Stop::Boundary(ExitKind::Fallthrough),
                            "{name} from={from:?} width={width:?} rounding={rounding} truncate={truncate} memory={memory}"
                        );
                        assert_eq!(
                            guest(actual),
                            guest(expected),
                            "{name} from={from:?} rounding={rounding} truncate={truncate}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn packed_integer_results_and_status_match_four_independent_lane_models() {
    let inputs = packed_inputs();
    for memory in [false, true] {
        for source in [3, 7] {
            if memory && source == 7 {
                continue;
            }
            for truncate in [false, true] {
                for rounding in 0..4 {
                    let instruction = packed_instruction(truncate, memory, source);
                    let mut fixture = Fixture::new(CAPACITY);
                    let code = fixture.precise_round_code(PC, &instruction);
                    for (group, bits) in inputs.as_chunks::<4>().0.iter().copied().enumerate() {
                        let input =
                            core::array::from_fn(|index| bits[index / 4].to_le_bytes()[index % 4]);
                        if memory {
                            fixture.write_bytes(SLOT as usize, &input);
                        }
                        let mut before = state(&fixture);
                        if !memory {
                            before.q[source as usize] = input;
                        }
                        before.mxcsr = 0x1f80 | (rounding << 13);
                        let outcomes = packed_outcomes(bits, if truncate { 3 } else { rounding });
                        let expected = packed_expected(&before, instruction.len(), &outcomes);
                        let mut actual = before;
                        assert_eq!(
                            fixture.execute(&code, &mut actual),
                            Stop::Boundary(ExitKind::Fallthrough),
                            "group={group} rounding={rounding} truncate={truncate} memory={memory} source={source}"
                        );
                        assert_eq!(
                            guest(actual),
                            guest(expected),
                            "group={group} rounding={rounding} truncate={truncate} memory={memory} source={source}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn packed_unmasked_invalid_and_precision_do_not_commit_any_lane_or_status() {
    for (bits, mask, kind, code) in [
        (
            [0x3f80_0000, 0x3f80_0000, 0x7fc1_2345, 0x3f80_0000],
            0x80,
            ExitKind::X64InvalidOperation,
            linux_raw_sys::general::FPE_FLTINV as i32,
        ),
        (
            [0x3fbe_147b, 0x3f80_0000, 0x3f80_0000, 0x3f80_0000],
            0x1000,
            ExitKind::X64InexactResult,
            linux_raw_sys::general::FPE_FLTRES as i32,
        ),
    ] {
        let bits: [u32; 4] = bits;
        let instruction = packed_instruction(false, false, 7);
        let mut fixture = Fixture::new(CAPACITY);
        let executable = fixture.precise_round_code(PC, &instruction);
        let mut before = state(&fixture);
        before.q[7] = core::array::from_fn(|index| bits[index / 4].to_le_bytes()[index % 4]);
        before.mxcsr &= !mask;
        let mut actual = before.clone();
        let Stop::Fault(fault) = fixture.execute(&executable, &mut actual) else {
            panic!("unmasked packed conversion exception did not fault")
        };
        assert_eq!(
            (fault.signal(), fault.code(), fault.address()),
            (libc::SIGFPE, code, PC)
        );
        let mut expected = before;
        expected.exit = kind.encode(instruction.len() as u8);
        assert_eq!(guest(actual), guest(expected));
    }
}

#[test]
fn packed_integer_memory_commit_publishes_all_lanes_and_status_together() {
    let bits: [u32; 4] = [0x3fbe_147b, 0x3fc0_0000, 0x4020_0000, 0x4060_0000];
    let input: [u8; 16] = core::array::from_fn(|index| bits[index / 4].to_le_bytes()[index % 4]);
    let instruction = packed_instruction(false, true, 3);
    let mut fixture = Fixture::new(CAPACITY);
    let artifact = Fixture::artifact(PC, &instruction, Fixture::precise_round());
    let point = artifact
        .state_points()
        .iter()
        .find(|point| point.memory)
        .unwrap();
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
                guest(actual),
                guest(packed_expected(
                    &before,
                    instruction.len(),
                    &packed_outcomes(bits, 0),
                ))
            );
        } else {
            assert_eq!(guest(actual), guest(before));
        }
    }
}

#[test]
fn unmasked_invalid_and_precision_are_distinct_precise_faults() {
    for (input, mask, kind, code) in [
        (
            f64::from_bits(0x7ff8_1234_5678_9abc),
            0x80,
            ExitKind::X64InvalidOperation,
            linux_raw_sys::general::FPE_FLTINV as i32,
        ),
        (
            1.49,
            0x1000,
            ExitKind::X64InexactResult,
            linux_raw_sys::general::FPE_FLTRES as i32,
        ),
    ] {
        let mut fixture = Fixture::new(CAPACITY);
        let instruction = instruction(Width::Double, false);
        let executable = fixture.precise_round_code(PC, &instruction);
        let mut before = state(&fixture);
        before.q[7][..8].copy_from_slice(&input.to_bits().to_le_bytes());
        before.mxcsr &= !mask;
        let mut actual = before.clone();
        let Stop::Fault(fault) = fixture.execute(&executable, &mut actual) else {
            panic!("unmasked conversion exception did not fault")
        };
        assert_eq!(
            (fault.signal(), fault.code(), fault.address()),
            (libc::SIGFPE, code, PC)
        );
        let mut expected = before;
        expected.exit = kind.encode(instruction.len() as u8);
        assert_eq!(guest(actual), guest(expected));
    }

    let mut fixture = Fixture::new(CAPACITY);
    let instruction = instruction(Width::Double, false);
    let executable = fixture.precise_round_code(PC, &instruction);
    let input = f64::from_bits(0x7ff8_1234_5678_9abc);
    let mut before = state(&fixture);
    before.q[7][..8].copy_from_slice(&input.to_bits().to_le_bytes());
    before.mxcsr &= !0x1000;
    let expected = expected(
        &before,
        instruction.len(),
        model(input, 0, Width::Double),
        Width::Double,
    );
    let mut actual = before;
    assert_eq!(
        fixture.execute(&executable, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(guest(actual), guest(expected));
}

#[test]
fn integer_conversion_memory_faults_and_commit_points_are_exact() {
    let input = 1.49_f64;
    let instruction = instruction(Width::Double, true);
    let mut fixture = Fixture::new(CAPACITY);
    let artifact = Fixture::artifact(PC, &instruction, Fixture::precise_round());
    let point = artifact
        .state_points()
        .iter()
        .find(|point| point.memory)
        .unwrap();
    fixture.write_bytes(SLOT as usize, &input.to_bits().to_le_bytes());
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
                guest(actual),
                guest(expected(
                    &before,
                    instruction.len(),
                    model(input, 0, Width::Double),
                    Width::Double
                ))
            );
        } else {
            assert_eq!(guest(actual), guest(before));
        }
    }

    let code = fixture.precise_round_code(PC, &instruction);
    let mut before = state(&fixture);
    before.gpr[3] = CAPACITY as u64 - 2;
    let mut actual = before.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("out-of-window integer conversion did not fault")
    };
    assert_eq!(fault.signal(), libc::SIGSEGV);
    assert_eq!(guest(actual), guest(before));
}

#[test]
fn integer_conversion_traps_commit_the_temporary_result_once() {
    let input = 1.49_f64;
    let instruction = instruction(Width::Double, false);
    let artifact = Fixture::artifact(PC, &instruction, Fixture::precise_round());
    for offset in (0..artifact.code().len()).step_by(4) {
        let mut fixture = Fixture::new(CAPACITY);
        let mut before = state(&fixture);
        before.q[7][..8].copy_from_slice(&input.to_bits().to_le_bytes());
        before.mxcsr = 0x5f80;
        let after = expected(
            &before,
            instruction.len(),
            model(input, 2, Width::Double),
            Width::Double,
        );
        let code = fixture.publish(artifact.with_trap(offset));
        let mut actual = before.clone();
        match fixture.execute(&code, &mut actual) {
            Stop::Fault(fault) => {
                assert_eq!(fault.signal(), libc::SIGTRAP, "offset={offset}");
                if actual.pc == before.pc {
                    assert_eq!(guest(actual), guest(before), "offset={offset}");
                } else {
                    assert_eq!(guest(actual), guest(after), "offset={offset}");
                }
            }
            Stop::Boundary(ExitKind::Fallthrough) => assert_eq!(guest(actual), guest(after)),
            other => panic!("offset={offset}: {other:?}"),
        }
    }
}

#[test]
fn native_conversions_keep_x86_results_without_mxcsr_commit() {
    // 默认 FASTROUND=1：结果值（含 indefinite）与同一模型一致；全部异常不屏蔽也不交付
    // #XM，MXCSR 不变，FPCR 已跟随 MXCSR.RC。
    let inputs = inputs();
    for (from, truncate) in [
        (Width::Word, false),
        (Width::Word, true),
        (Width::Double, false),
        (Width::Double, true),
    ] {
        for width in [Width::Word, Width::Double] {
            for memory in [false, true] {
                let instruction = conversion_instruction(from, truncate, width, memory);
                let mut fixture = Fixture::new(CAPACITY);
                let code = fixture.code(PC, &instruction);
                for rounding in 0..4 {
                    for &(name, input) in &inputs {
                        let (raw, model_input, bytes) = if from == Width::Word {
                            let value = input as f32;
                            (u64::from(value.to_bits()), f64::from(value), 4)
                        } else {
                            (input.to_bits(), input, 8)
                        };
                        fixture.write_bytes(SLOT as usize, &raw.to_le_bytes()[..bytes]);
                        let mut before = state(&fixture);
                        before.q[7][..bytes].copy_from_slice(&raw.to_le_bytes()[..bytes]);
                        before.mxcsr = rounding << 13;
                        before.fpcr = Fixture::mxcsr_fpcr(before.fpcr, before.mxcsr);
                        let outcome =
                            model(model_input, if truncate { 3 } else { rounding }, width);
                        let mut expected = finish(&before, instruction.len());
                        expected.gpr[0] = if width == Width::Word {
                            u64::from(outcome.value as u32)
                        } else {
                            outcome.value as u64
                        };
                        let mut actual = before;
                        let context = format!(
                            "{name} from={from:?} truncate={truncate} width={width:?} rounding={rounding} memory={memory}"
                        );
                        assert_eq!(
                            fixture.execute(&code, &mut actual),
                            Stop::Boundary(ExitKind::Fallthrough),
                            "{context}"
                        );
                        assert_eq!(guest(actual), guest(expected), "{context}");
                    }
                }
            }
        }
    }
}

#[test]
fn native_packed_conversions_keep_x86_results_without_mxcsr_commit() {
    let inputs = packed_inputs();
    for (memory, source) in [(false, 3), (false, 7), (true, 3)] {
        for truncate in [false, true] {
            let insn = packed_instruction(truncate, memory, source);
            let mut fixture = Fixture::new(CAPACITY);
            let code = fixture.code(PC, &insn);
            for rounding in 0..4 {
                for bits in inputs.as_chunks::<4>().0.iter().copied() {
                    let raw = core::array::from_fn(|i| bits[i / 4].to_le_bytes()[i % 4]);
                    let mut before = state(&fixture);
                    if memory {
                        fixture.write_bytes(SLOT as usize, &raw);
                    } else {
                        before.q[source as usize] = raw;
                    }
                    before.mxcsr = rounding << 13;
                    before.fpcr = Fixture::mxcsr_fpcr(before.fpcr, before.mxcsr);
                    let outcomes = packed_outcomes(bits, if truncate { 3 } else { rounding });
                    let mut expected = finish(&before, insn.len());
                    for (lane, outcome) in outcomes.iter().enumerate() {
                        expected.q[3][lane * 4..lane * 4 + 4]
                            .copy_from_slice(&(outcome.value as u32).to_le_bytes());
                    }
                    let mut actual = before;
                    let stop = fixture.execute(&code, &mut actual);
                    assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
                    assert_eq!(guest(actual), guest(expected));
                }
            }
        }
    }
}
