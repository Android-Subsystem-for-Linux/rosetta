//! 打包整数/浮点转换的源切片、舍入与两半部状态提交。
use super::*;
use crate::ir::VectorPackedConvert;

fn native(mut frame: Frame) -> Frame {
    frame.fpsr &= !0xbf;
    frame
}

fn same_native(actual: &Frame, expected: &Frame) -> bool {
    native(actual.clone()) == native(expected.clone())
}

pub(super) fn differences(actual: &Frame, expected: &Frame) -> String {
    let actual = native(actual.clone());
    let expected = native(expected.clone());
    let mut result = String::new();
    macro_rules! field {
        ($name:ident) => {
            if actual.$name != expected.$name {
                result.push_str(&format!(
                    " {}={:x?}/{:x?}",
                    stringify!($name),
                    actual.$name,
                    expected.$name
                ));
            }
        };
    }
    for index in 0..actual.gpr.len() {
        if actual.gpr[index] != expected.gpr[index] {
            result.push_str(&format!(
                " gpr{index}={:x}/{:x}",
                actual.gpr[index], expected.gpr[index]
            ));
        }
    }
    for index in 0..actual.q.len() {
        if actual.q[index] != expected.q[index] {
            result.push_str(&format!(
                " q{index}={:02x?}/{:02x?}",
                actual.q[index], expected.q[index]
            ));
        }
    }
    field!(sp);
    field!(pc);
    field!(flags);
    field!(tls);
    field!(deferred);
    field!(fpcr);
    field!(fpsr);
    field!(window_base);
    field!(exit);
    field!(x87_status);
    field!(x87_selectors);
    field!(x87_ip);
    field!(x87_dp);
    field!(mxcsr);
    field!(x87);
    result
}

fn next_up(value: f32) -> f32 {
    if value.is_sign_positive() {
        f32::from_bits(value.to_bits() + 1)
    } else {
        f32::from_bits(value.to_bits() - 1)
    }
}

fn next_down(value: f32) -> f32 {
    if value.is_sign_positive() {
        f32::from_bits(value.to_bits() - 1)
    } else {
        f32::from_bits(value.to_bits() + 1)
    }
}

fn dword_to_single(value: i32, rounding: u64) -> (u32, bool) {
    let nearest = value as f32;
    if nearest as f64 == value as f64 {
        return (nearest.to_bits(), false);
    }
    let converted = match rounding {
        0x4000 if (nearest as f64) < value as f64 => next_up(nearest),
        0x2000 if (nearest as f64) > value as f64 => next_down(nearest),
        0x6000 if value >= 0 && (nearest as f64) > value as f64 => next_down(nearest),
        0x6000 if value < 0 && (nearest as f64) < value as f64 => next_up(nearest),
        _ => nearest,
    };
    (converted.to_bits(), converted as f64 != value as f64)
}

fn single_to_double(bits: u32) -> (u64, bool) {
    let fraction = bits & 0x007f_ffff;
    let nan = bits & 0x7f80_0000 == 0x7f80_0000 && fraction != 0;
    if nan {
        return (
            (u64::from(bits & 0x8000_0000) << 32)
                | 0x7ff0_0000_0000_0000
                | (u64::from(fraction) << 29)
                | 0x0008_0000_0000_0000,
            bits & 0x0040_0000 == 0,
        );
    }
    (f64::from(f32::from_bits(bits)).to_bits(), false)
}

fn double_to_single(bits: u64, rounding: u64) -> (u32, u64) {
    let fraction = bits & 0x000f_ffff_ffff_ffff;
    if bits & 0x7ff0_0000_0000_0000 == 0x7ff0_0000_0000_0000 && fraction != 0 {
        let output = ((bits >> 32) as u32 & 0x8000_0000)
            | 0x7f80_0000
            | ((fraction >> 29) as u32)
            | 0x0040_0000;
        return (output, u64::from(bits & 0x0008_0000_0000_0000 == 0));
    }
    let value = f64::from_bits(bits);
    let nearest = value as f32;
    let converted = match rounding {
        0x4000 if (nearest as f64) < value => next_up(nearest),
        0x2000 if (nearest as f64) > value => next_down(nearest),
        0x6000 if value >= 0.0 && (nearest as f64) > value => next_down(nearest),
        0x6000 if value < 0.0 && (nearest as f64) < value => next_up(nearest),
        _ => nearest,
    };
    let exact = converted as f64 == value;
    let mut status = if exact { 0 } else { 0x20 };
    if nearest.is_infinite() && value.is_finite() {
        status |= 0x08;
    }
    if !exact && (converted == 0.0 || converted.is_subnormal()) {
        status |= 0x10;
    }
    (converted.to_bits(), status)
}

#[derive(Clone, Copy)]
struct ExpectedConversion {
    low: [u8; 16],
    high: [u8; 16],
    lower_status: u64,
    status: u64,
}

fn expected_conversion(
    kind: VectorPackedConvert,
    source: [u32; 8],
    rounding: u64,
) -> ExpectedConversion {
    let mut singles = [0u32; 8];
    let mut doubles = [0u64; 4];
    let mut lower_status = 0;
    let mut status = 0;
    match kind {
        VectorPackedConvert::DwordsToSingles => {
            for lane in 0..8 {
                let (value, inexact) = dword_to_single(source[lane] as i32, rounding);
                singles[lane] = value;
                status |= u64::from(inexact) << 5;
                if lane < 4 {
                    lower_status |= u64::from(inexact) << 5;
                }
            }
            ExpectedConversion {
                low: dwords(singles[..4].try_into().unwrap()),
                high: dwords(singles[4..].try_into().unwrap()),
                lower_status,
                status,
            }
        }
        VectorPackedConvert::SinglesToDoubles | VectorPackedConvert::DwordsToDoubles => {
            for lane in 0..4 {
                if kind == VectorPackedConvert::SinglesToDoubles {
                    let (value, invalid) = single_to_double(source[lane]);
                    doubles[lane] = value;
                    status |= u64::from(invalid);
                    if lane < 2 {
                        lower_status |= u64::from(invalid);
                    }
                } else {
                    doubles[lane] = (source[lane] as i32 as f64).to_bits();
                }
            }
            ExpectedConversion {
                low: qwords(doubles[..2].try_into().unwrap()),
                high: qwords(doubles[2..].try_into().unwrap()),
                lower_status,
                status,
            }
        }
        VectorPackedConvert::DoublesToSingles => {
            for lane in 0..4 {
                let raw = u64::from(source[lane * 2]) | (u64::from(source[lane * 2 + 1]) << 32);
                let (value, flags) = double_to_single(raw, rounding);
                singles[lane] = value;
                status |= flags;
                if lane < 2 {
                    lower_status |= flags;
                }
            }
            ExpectedConversion {
                low: dwords([singles[0], singles[1], 0, 0]),
                high: dwords([singles[2], singles[3], 0, 0]),
                lower_status,
                status,
            }
        }
    }
}

fn precise_target() -> crate::target::Target {
    Fixture::precise_round().with_x64_fast_nan(false)
}

fn expected_frame(
    before: &Frame,
    length: usize,
    vex: bool,
    wide: bool,
    conversion: &ExpectedConversion,
    rounding: u64,
    precise: bool,
) -> Frame {
    let mut expected = finish(before, length);
    expected.q[2] = conversion.low;
    if vex {
        expected.q[18] = if wide { conversion.high } else { [0; 16] };
    }
    if precise {
        expected.mxcsr |= if wide {
            conversion.status
        } else {
            conversion.lower_status
        };
        let native_rounding = match rounding {
            0 => 0,
            0x2000 => 2,
            0x4000 => 1,
            0x6000 => 3,
            _ => unreachable!("x64 rounding mode"),
        };
        expected.fpcr = (before.fpcr & !0x00c0_0000) | (native_rounding << 22);
    }
    expected
}

fn forms(kind: VectorPackedConvert) -> (Vec<u8>, u8, u8) {
    match kind {
        VectorPackedConvert::DwordsToSingles => (vec![0x0f, 0x5b], 0xf8, 0xfc),
        VectorPackedConvert::SinglesToDoubles => (vec![0x0f, 0x5a], 0xf8, 0xfc),
        VectorPackedConvert::DwordsToDoubles => (vec![0xf3, 0x0f, 0xe6], 0xfa, 0xfe),
        VectorPackedConvert::DoublesToSingles => (vec![0x66, 0x0f, 0x5a], 0xf9, 0xfd),
    }
}

fn conversion_cases(
    kind: VectorPackedConvert,
    before: &Frame,
    conversion: ExpectedConversion,
    rounding: u64,
    precise: bool,
) -> Vec<(Vec<u8>, Frame)> {
    let (legacy, narrow, wide) = forms(kind);
    let mut cases = Vec::new();
    for (vex, upper, prefix) in [(false, false, 0), (true, false, narrow), (true, true, wide)] {
        for memory in [false, true] {
            let modrm = if memory { 0x13 } else { 0xd3 };
            let mut bytes = if vex {
                vec![0xc5, prefix, 0x5a, modrm]
            } else {
                let mut bytes = legacy.clone();
                bytes.push(modrm);
                bytes
            };
            if kind == VectorPackedConvert::DwordsToSingles && vex {
                bytes[2] = 0x5b;
            } else if kind == VectorPackedConvert::DwordsToDoubles && vex {
                bytes[2] = 0xe6;
            }
            cases.push((
                bytes.clone(),
                expected_frame(
                    before,
                    bytes.len(),
                    vex,
                    upper,
                    &conversion,
                    rounding,
                    precise,
                ),
            ));
        }
    }
    cases
}

fn source() -> [u32; 8] {
    [
        0,
        1,
        0x7fc1_2345,
        0x7f81_2345,
        0x4000_0001,
        0xc000_0001,
        0x8000_0000,
        0x7fff_ffff,
    ]
}

fn double_words(values: [u64; 4]) -> [u32; 8] {
    core::array::from_fn(|index| (values[index / 2] >> ((index % 2) * 32)) as u32)
}

fn inputs(kind: VectorPackedConvert) -> Vec<[u32; 8]> {
    if kind == VectorPackedConvert::DoublesToSingles {
        vec![
            double_words([
                0x3ff0_0000_1000_0000,
                0x7fef_ffff_ffff_ffff,
                0x7ff8_1234_5678_9abc,
                0x7ff0_1234_5678_9abc,
            ]),
            double_words([
                0,
                0x3690_0000_0000_0000,
                0x3ff0_0000_0000_0000,
                0xbff0_0000_0000_0000,
            ]),
        ]
    } else {
        vec![source()]
    }
}

fn before(fixture: &Fixture, source: [u32; 8], rounding: u64) -> Frame {
    let mut before = state(fixture);
    before.gpr[3] = 0x2000;
    before.q[3] = dwords(source[..4].try_into().unwrap());
    before.q[19] = dwords(source[4..].try_into().unwrap());
    before.mxcsr = (before.mxcsr & !0x6000) | rounding;
    before
}

#[test]
fn packed_conversions_cover_rounding_source_slices_and_status() {
    for precise in [false, true] {
        let compile_target = if precise { precise_target() } else { target() };
        for kind in [
            VectorPackedConvert::DwordsToSingles,
            VectorPackedConvert::SinglesToDoubles,
            VectorPackedConvert::DwordsToDoubles,
            VectorPackedConvert::DoublesToSingles,
        ] {
            for source in inputs(kind) {
                for rounding in [0, 0x2000, 0x4000, 0x6000] {
                    let conversion = expected_conversion(kind, source, rounding);
                    let mut fixture = Fixture::new(CAPACITY);
                    fixture.write_bytes(0x2000, &dword_bytes(source));
                    let mut before = before(&fixture, source, rounding);
                    if !precise {
                        before.fpcr = Fixture::mxcsr_fpcr(before.fpcr, before.mxcsr);
                    }
                    for (bytes, expected) in
                        conversion_cases(kind, &before, conversion, rounding, precise)
                    {
                        let code = fixture.publish(Fixture::artifact(PC, &bytes, compile_target));
                        let mut actual = before.clone();
                        assert_eq!(
                            fixture.execute(&code, &mut actual),
                            Stop::Boundary(ExitKind::Fallthrough)
                        );
                        assert!(
                            same_native(&actual, &expected),
                            "precise={precise} bytes={bytes:02x?} differences={}",
                            differences(&actual, &expected)
                        );
                    }
                }
            }
        }
    }
}

fn every_conversion_brk(
    fixture: &mut Fixture,
    bytes: &[u8],
    before: &Frame,
    expected: &Frame,
    compile_target: crate::target::Target,
) {
    let artifact = Fixture::artifact(PC, bytes, compile_target);
    for offset in (0..artifact.code().len()).step_by(4) {
        let trapped = artifact.with_trap(offset);
        capture(&trapped);
        let code = fixture.publish(trapped);
        let mut actual = before.clone();
        match fixture.execute(&code, &mut actual) {
            Stop::Fault(fault) => {
                assert_eq!(fault.signal(), libc::SIGTRAP, "offset={offset}");
                assert!(
                    same_native(&actual, before) || same_native(&actual, expected),
                    "partial conversion commit at {offset}: {}",
                    differences(
                        &actual,
                        if actual.pc == before.pc {
                            before
                        } else {
                            expected
                        }
                    )
                );
            }
            Stop::Boundary(ExitKind::Fallthrough) => assert!(same_native(&actual, expected)),
            other => panic!("offset={offset}: {other:?}"),
        }
    }
}

#[test]
fn every_packed_conversion_brk_has_original_or_complete_state() {
    for precise in [false, true] {
        let compile_target = if precise { precise_target() } else { target() };
        for kind in [
            VectorPackedConvert::DwordsToSingles,
            VectorPackedConvert::SinglesToDoubles,
            VectorPackedConvert::DwordsToDoubles,
            VectorPackedConvert::DoublesToSingles,
        ] {
            let source = inputs(kind)[0];
            let conversion = expected_conversion(kind, source, 0);
            let mut fixture = Fixture::new(CAPACITY);
            fixture.write_bytes(0x2000, &dword_bytes(source));
            let before = before(&fixture, source, 0);
            for (bytes, expected) in conversion_cases(kind, &before, conversion, 0, precise) {
                every_conversion_brk(&mut fixture, &bytes, &before, &expected, compile_target);
            }
        }
    }
}

#[test]
fn packed_snan_fault_does_not_publish_either_half() {
    let source = source();
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = before(&fixture, source, 0);
    before.mxcsr &= !0x80;
    let bytes = [0xc5, 0xfc, 0x5a, 0xd3];
    let code = fixture.publish(Fixture::artifact(PC, &bytes, precise_target()));
    let mut actual = before.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("unmasked packed SNaN did not fault")
    };
    assert_eq!(fault.signal(), libc::SIGFPE);
    let mut expected = before;
    expected.exit = ExitKind::X64InvalidOperation.encode(bytes.len() as u8);
    assert!(
        same_native(&actual, &expected),
        "differences={}",
        differences(&actual, &expected)
    );
}

#[test]
fn packed_pd2ps_snan_fault_does_not_publish_either_half() {
    let source = inputs(VectorPackedConvert::DoublesToSingles)[0];
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = before(&fixture, source, 0);
    before.mxcsr &= !0x80;
    let bytes = [0xc5, 0xfd, 0x5a, 0xd3];
    let code = fixture.publish(Fixture::artifact(PC, &bytes, precise_target()));
    let mut actual = before.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("unmasked PD2PS SNaN did not fault")
    };
    assert_eq!(fault.signal(), libc::SIGFPE);
    let mut expected = before;
    expected.exit = ExitKind::X64InvalidOperation.encode(bytes.len() as u8);
    assert!(
        same_native(&actual, &expected),
        "differences={}",
        differences(&actual, &expected)
    );
}
