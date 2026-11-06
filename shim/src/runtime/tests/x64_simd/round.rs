//! ROUND 四形式、立即数/当前 RC、NaN 和 PE 抑制的独立模型。
use super::*;
use crate::ir::Width;

fn value(bits: u64, width: Width) -> f64 {
    match width {
        Width::Word => f64::from(f32::from_bits(bits as u32)),
        Width::Double => f64::from_bits(bits),
        _ => unreachable!("ROUND width"),
    }
}

fn bits(value: f64, width: Width) -> u64 {
    match width {
        Width::Word => u64::from((value as f32).to_bits()),
        Width::Double => value.to_bits(),
        _ => unreachable!("ROUND width"),
    }
}

fn model(input: u64, width: Width, control: u8, rounding: u64) -> (u64, u64) {
    let (exponent, fraction, quiet) = match width {
        Width::Word => (0x7f80_0000, 0x007f_ffff, 0x0040_0000),
        Width::Double => (
            0x7ff0_0000_0000_0000,
            0x000f_ffff_ffff_ffff,
            0x0008_0000_0000_0000,
        ),
        _ => unreachable!("ROUND width"),
    };
    let nan = input & exponent == exponent && input & fraction != 0;
    if nan {
        let signaling = input & quiet == 0;
        return (input | quiet, u64::from(signaling));
    }
    if input & exponent == exponent {
        return (input, 0);
    }
    let input_value = value(input, width);
    let mode = if control & 4 != 0 {
        rounding
    } else {
        u64::from(control & 3)
    };
    let floor = input_value.floor();
    let rounded = match mode {
        0 => {
            let fraction = input_value - floor;
            if fraction < 0.5 || fraction == 0.5 && (floor as i64) & 1 == 0 {
                floor
            } else {
                floor + 1.0
            }
        }
        1 => floor,
        2 => input_value.ceil(),
        3 => input_value.trunc(),
        _ => unreachable!("ROUND mode"),
    };
    let output = bits(rounded, width);
    let status = if control & 8 == 0 && output != input {
        0x20
    } else {
        0
    };
    (output, status)
}

fn instruction(width: Width, scalar: bool, control: u8, memory: bool, source: u8) -> Vec<u8> {
    let opcode = match (width, scalar) {
        (Width::Word, false) => 0x3a08,
        (Width::Double, false) => 0x3a09,
        (Width::Word, true) => 0x3a0a,
        (Width::Double, true) => 0x3a0b,
        _ => unreachable!("ROUND form"),
    };
    let mut bytes = encoding(
        Some(0x66),
        opcode,
        3,
        if memory { 3 } else { source },
        memory,
        false,
    );
    bytes.push(control);
    bytes
}

fn native(mut frame: Frame) -> Frame {
    frame.fpsr &= !0xbf;
    frame
}

fn expected(
    before: &Frame,
    length: usize,
    input: u64,
    width: Width,
    scalar: bool,
    control: u8,
    rounding: u64,
) -> Frame {
    let (output, status) = model(input, width, control, rounding);
    let bytes = usize::from(width.bits() / 8);
    let mut after = finish(before, length);
    if scalar {
        after.q[3][..bytes].copy_from_slice(&output.to_le_bytes()[..bytes]);
    } else {
        for lane in 0..16 / bytes {
            after.q[3][lane * bytes..(lane + 1) * bytes]
                .copy_from_slice(&output.to_le_bytes()[..bytes]);
        }
    }
    after.mxcsr |= status;
    after
}

/// `precise` 为 false 时是默认的原生路径：FPCR 已跟随 MXCSR，异常全部不屏蔽也不交付
/// `#XM`，MXCSR 不累计状态，结果值仍由同一模型决定。
#[expect(
    clippy::too_many_arguments,
    reason = "每个参数都是一个独立的指令形式维度"
)]
fn check(
    input: u64,
    width: Width,
    scalar: bool,
    control: u8,
    rounding: u64,
    memory: bool,
    source: u8,
    precise: bool,
) {
    let instruction = instruction(width, scalar, control, memory, source);
    let mut fixture = Fixture::new(CAPACITY);
    let code = if precise {
        fixture.precise_round_code(PC, &instruction)
    } else {
        fixture.code(PC, &instruction)
    };
    let bytes = usize::from(width.bits() / 8);
    let mut before = state(&fixture);
    if memory {
        let input: [u8; 16] = core::array::from_fn(|index| {
            if scalar && index >= bytes {
                0
            } else {
                input.to_le_bytes()[index % bytes]
            }
        });
        fixture.write_bytes(SLOT as usize, &input);
    } else {
        for lane in 0..if scalar { 1 } else { 16 / bytes } {
            before.q[source as usize][lane * bytes..(lane + 1) * bytes]
                .copy_from_slice(&input.to_le_bytes()[..bytes]);
        }
    }
    before.mxcsr = if precise { 0x1f80 } else { 0 } | (rounding << 13);
    before.fpcr = Fixture::mxcsr_fpcr(before.fpcr, before.mxcsr);
    let mut expected = expected(
        &before,
        instruction.len(),
        input,
        width,
        scalar,
        control,
        rounding,
    );
    if !precise {
        expected.mxcsr = before.mxcsr;
    }
    let mut actual = before;
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough),
        "width={width:?} scalar={scalar} control={control:#x} rounding={rounding} memory={memory} source={source}"
    );
    assert_eq!(
        native(actual),
        native(expected),
        "width={width:?} scalar={scalar} control={control:#x} rounding={rounding} memory={memory} source={source}"
    );
}

fn inputs(width: Width) -> [u64; 16] {
    [
        bits(1.0, width),
        bits(1.3, width),
        bits(1.5, width),
        bits(1.8, width),
        bits(2.5, width),
        bits(3.5, width),
        bits(-1.3, width),
        bits(-1.5, width),
        bits(-2.5, width),
        bits(0.1, width),
        bits(-0.0, width),
        bits(f64::INFINITY, width),
        bits(f64::NEG_INFINITY, width),
        if width == Width::Word {
            0x7fc1_2345
        } else {
            0x7ff8_1234_5678_9abc
        },
        if width == Width::Word {
            0x7f81_2345
        } else {
            0x7ff0_1234_5678_9abc
        },
        bits(0.0, width),
    ]
}

#[test]
fn every_form_control_and_current_rounding_matches_the_independent_model() {
    for (width, scalar) in [
        (Width::Word, false),
        (Width::Double, false),
        (Width::Word, true),
        (Width::Double, true),
    ] {
        for input in inputs(width) {
            for control in 0..16 {
                for rounding in 0..4 {
                    if control & 4 == 0 && rounding != 0 && rounding != 3 {
                        continue;
                    }
                    for precise in [true, false] {
                        check(input, width, scalar, control, rounding, false, 7, precise);
                    }
                }
            }
            for control in [4, 12] {
                for memory in [false, true] {
                    for source in [3, 7] {
                        if memory && source == 7 {
                            continue;
                        }
                        for precise in [true, false] {
                            check(input, width, scalar, control, 0, memory, source, precise);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn unmasked_round_exceptions_and_precision_suppression_are_distinct() {
    for (input, control, mask, fault) in [
        (0x7ff0_1234_5678_9abc, 4, 0x80, true),
        (bits(1.3, Width::Double), 4, 0x1000, true),
        (bits(1.3, Width::Double), 12, 0x1000, false),
    ] {
        let instruction = instruction(Width::Double, true, control, false, 7);
        let mut fixture = Fixture::new(CAPACITY);
        let code = fixture.precise_round_code(PC, &instruction);
        let mut before = state(&fixture);
        before.q[7][..8].copy_from_slice(&input.to_le_bytes());
        before.mxcsr &= !mask;
        let mut actual = before.clone();
        let stop = fixture.execute(&code, &mut actual);
        if fault {
            let Stop::Fault(fault) = stop else {
                panic!("unmasked ROUND exception did not fault")
            };
            assert_eq!(fault.signal(), libc::SIGFPE);
            let mut expected = before;
            expected.exit = if input == 0x7ff0_1234_5678_9abc {
                ExitKind::X64InvalidOperation.encode(instruction.len() as u8)
            } else {
                ExitKind::X64InexactResult.encode(instruction.len() as u8)
            };
            assert_eq!(native(actual), native(expected));
        } else {
            assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
            assert_eq!(
                native(actual),
                native(expected(
                    &before,
                    instruction.len(),
                    input,
                    Width::Double,
                    true,
                    control,
                    0,
                ))
            );
        }
    }
}
