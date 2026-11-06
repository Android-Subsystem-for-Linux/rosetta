//! CVTSI2SS/CVTSI2SD 的整数位模型、全部 RC 与精确提交。
use super::*;
use crate::ir::Width;

fn model(raw: u64, from: Width, to: Width, rounding: u64) -> (u64, u64) {
    let signed = if from == Width::Word {
        i128::from(raw as u32 as i32)
    } else {
        i128::from(raw as i64)
    };
    if signed == 0 {
        return (0, 0);
    }
    let negative = signed < 0;
    let magnitude = signed.unsigned_abs();
    let precision = if to == Width::Word { 24 } else { 53 };
    let mut exponent = 127 - magnitude.leading_zeros() + if to == Width::Word { 127 } else { 1023 };
    let mut inexact = false;
    let significand = if magnitude.leading_zeros() >= 128 - precision {
        magnitude << (precision - 1 - (127 - magnitude.leading_zeros()))
    } else {
        let shift = 128 - precision - magnitude.leading_zeros();
        let mut quotient = magnitude >> shift;
        let remainder = magnitude & ((1_u128 << shift) - 1);
        inexact = remainder != 0;
        let halfway = 1_u128 << (shift - 1);
        let increment = match rounding {
            0 => remainder > halfway || remainder == halfway && quotient & 1 != 0,
            1 => negative && inexact,
            2 => !negative && inexact,
            3 => false,
            _ => unreachable!("CVTSI rounding"),
        };
        if increment {
            quotient += 1;
        }
        if quotient == 1_u128 << precision {
            quotient >>= 1;
            exponent += 1;
        }
        quotient
    };
    let sign = if negative {
        if to == Width::Word {
            0x8000_0000
        } else {
            0x8000_0000_0000_0000
        }
    } else {
        0
    };
    let mantissa = significand & ((1_u128 << (precision - 1)) - 1);
    (
        sign | (u64::from(exponent) << (precision - 1)) | mantissa as u64,
        if inexact { 0x20 } else { 0 },
    )
}

fn inputs(from: Width) -> [u64; 12] {
    if from == Width::Word {
        [
            0,
            1,
            u64::from(u32::MAX),
            0x8000_0000,
            0x7fff_ffff,
            0x0100_0001,
            0x0100_0002,
            0x0100_0003,
            0x0080_0001,
            0x007f_ffff,
            0x1234_5678,
            0xfedc_ba98,
        ]
    } else {
        [
            0,
            1,
            u64::MAX,
            0x8000_0000_0000_0000,
            0x7fff_ffff_ffff_ffff,
            0x0020_0000_0000_0001,
            0x0020_0000_0000_0002,
            0x0020_0000_0000_0003,
            0x0100_0001,
            0x0020_0001,
            0x0123_4567_89ab_cdef,
            0xfedc_ba98_7654_3210,
        ]
    }
}

fn native(mut frame: Frame) -> Frame {
    frame.fpsr &= !0xbf;
    frame
}

/// `precise` 为 false 时是默认的原生路径：FPCR 已跟随 MXCSR，异常全部不屏蔽也不交付
/// `#XM`，MXCSR 不累计状态，结果值仍由同一模型决定。
fn check(raw: u64, from: Width, to: Width, rounding: u64, memory: bool, precise: bool) {
    let instruction = encoding(
        Some(if to == Width::Word { 0xf3 } else { 0xf2 }),
        0x2a,
        3,
        if memory { 3 } else { 5 },
        memory,
        from == Width::Double,
    );
    let instruction_length = instruction.len();
    let mut fixture = Fixture::new(CAPACITY);
    let code = if precise {
        fixture.precise_round_code(PC, &instruction)
    } else {
        fixture.code(PC, &instruction)
    };
    let mut before = state(&fixture);
    if memory {
        fixture.write_bytes(SLOT as usize + 1, &raw.to_le_bytes());
        before.gpr[3] = SLOT + 1;
    } else {
        before.gpr[5] = raw;
    }
    let (output, status) = model(raw, from, to, rounding);
    let mut expected;
    if precise {
        before.mxcsr = 0x1f80 | (rounding << 13);
        expected = finish(&before, instruction_length);
        let native_rounding = [0, 2, 1, 3][rounding as usize];
        expected.fpcr = (before.fpcr & !0x00c0_0000) | (native_rounding << 22);
        expected.mxcsr |= status;
    } else {
        before.mxcsr = rounding << 13;
        before.fpcr = Fixture::mxcsr_fpcr(before.fpcr, before.mxcsr);
        expected = finish(&before, instruction_length);
    }
    let bytes = if to == Width::Word { 4 } else { 8 };
    expected.q[3][..bytes].copy_from_slice(&output.to_le_bytes()[..bytes]);
    let mut actual = before;
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough),
        "raw={raw:#x} from={from:?} to={to:?} rounding={rounding} memory={memory}"
    );
    assert_eq!(
        native(actual),
        native(expected),
        "raw={raw:#x} from={from:?} to={to:?} rounding={rounding} memory={memory}"
    );
}

#[test]
fn every_source_destination_precision_and_rounding_matches_the_integer_model() {
    for from in [Width::Word, Width::Double] {
        for to in [Width::Word, Width::Double] {
            for memory in [false, true] {
                for rounding in 0..4 {
                    for input in inputs(from) {
                        check(input, from, to, rounding, memory, true);
                        check(input, from, to, rounding, memory, false);
                    }
                }
            }
        }
    }
}

#[test]
fn unmasked_inexact_integer_conversion_does_not_commit_destination_or_status() {
    let raw = 0x0020_0000_0000_0001;
    let instruction = encoding(Some(0xf2), 0x2a, 3, 5, false, true);
    let mut fixture = Fixture::new(CAPACITY);
    let code = fixture.precise_round_code(PC, &instruction);
    let mut before = state(&fixture);
    before.gpr[5] = raw;
    before.mxcsr &= !0x1000;
    let mut actual = before.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("unmasked CVTSI precision did not fault")
    };
    assert_eq!(
        (fault.signal(), fault.code(), fault.address()),
        (libc::SIGFPE, linux_raw_sys::general::FPE_FLTRES as i32, PC)
    );
    let mut expected = before;
    expected.fpcr &= !0x00c0_0000;
    expected.exit = ExitKind::X64InexactResult.encode(instruction.len() as u8);
    assert_eq!(native(actual), native(expected));
}
