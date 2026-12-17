//! CVTPD2DQ/CVTTPD2DQ 的逐 lane 舍入、indefinite 与精确恢复。
use super::*;

fn native(mut frame: Frame) -> Frame {
    frame.fpsr &= !0xbf;
    frame
}

fn same_native(actual: &Frame, expected: &Frame) -> bool {
    native(actual.clone()) == native(expected.clone())
}

fn execute_integer(
    fixture: &mut Fixture,
    before: &Frame,
    bytes: &[u8],
    expected: &Frame,
    compile_target: crate::target::Target,
) {
    let code = fixture.publish(Fixture::artifact(PC, bytes, compile_target));
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert!(same_native(&actual, expected), "bytes={bytes:02x?}");
}

fn every_integer_brk(
    fixture: &mut Fixture,
    bytes: &[u8],
    before: &Frame,
    expected: &Frame,
    original: &[u8],
    compile_target: crate::target::Target,
) {
    let artifact = Fixture::artifact(PC, bytes, compile_target);
    for offset in (0..artifact.code().len()).step_by(4) {
        fixture.write_bytes(0x2000, original);
        let trapped = artifact.with_trap(offset);
        capture(&trapped);
        let code = fixture.publish(trapped);
        let mut actual = before.clone();
        match fixture.execute(&code, &mut actual) {
            Stop::Fault(fault) => {
                assert_eq!(fault.signal(), libc::SIGTRAP, "offset={offset}");
                assert!(
                    same_native(&actual, before) || same_native(&actual, expected),
                    "partial PD2DQ commit at {offset}: pc={:x}/{:x} q2={:02x?}/{:02x?} q18={:02x?}/{:02x?} mxcsr={:x}/{:x} fpsr={:x}/{:x}",
                    actual.pc,
                    expected.pc,
                    actual.q[2],
                    expected.q[2],
                    actual.q[18],
                    expected.q[18],
                    actual.mxcsr,
                    expected.mxcsr,
                    actual.fpsr,
                    expected.fpsr,
                );
            }
            Stop::Boundary(ExitKind::Fallthrough) => assert!(same_native(&actual, expected)),
            other => panic!("offset={offset}: {other:?}"),
        }
    }
}

fn nearest(value: f64) -> f64 {
    let floor = value.floor();
    let fraction = value - floor;
    if fraction < 0.5 {
        floor
    } else if fraction > 0.5 {
        floor + 1.0
    } else if (floor as i64) % 2 == 0 {
        floor
    } else {
        floor + 1.0
    }
}

fn convert(bits: u64, rounding: u64, truncate: bool) -> (u32, u64) {
    let value = f64::from_bits(bits);
    if !value.is_finite() {
        return (0x8000_0000, 1);
    }
    let rounded = if truncate {
        value.trunc()
    } else {
        match rounding {
            0 => nearest(value),
            0x2000 => value.floor(),
            0x4000 => value.ceil(),
            0x6000 => value.trunc(),
            _ => unreachable!("x64 rounding mode"),
        }
    };
    if !(-2_147_483_648.0..=2_147_483_647.0).contains(&rounded) {
        return (0x8000_0000, 1);
    }
    let converted = rounded as i32 as u32;
    (converted, if rounded == value { 0 } else { 0x20 })
}

fn words(values: [u64; 4]) -> [u32; 8] {
    core::array::from_fn(|index| (values[index / 2] >> ((index % 2) * 32)) as u32)
}

fn inputs() -> Vec<[u32; 8]> {
    [
        [
            0,
            0x3ff0_0000_0000_0000,
            0x3fe0_0000_0000_0000,
            0x3ff8_0000_0000_0000,
        ],
        [
            0xbff8_0000_0000_0000,
            0x41df_ffff_ffe0_0000,
            0xc1e0_0000_0100_0000,
            0x7ff8_1234_5678_9abc,
        ],
        [
            0x7ff0_1234_5678_9abc,
            0x41df_ffff_ffd0_0000,
            0x3ff1_9999_9999_999a,
            0xbff1_9999_9999_999a,
        ],
    ]
    .into_iter()
    .map(words)
    .collect()
}

fn expected(source: [u32; 8], rounding: u64, truncate: bool) -> ([u32; 4], u64, u64) {
    let mut output = [0; 4];
    let mut lower_status = 0;
    let mut status = 0;
    for lane in 0..4 {
        let raw = u64::from(source[lane * 2]) | (u64::from(source[lane * 2 + 1]) << 32);
        let (value, flags) = convert(raw, rounding, truncate);
        output[lane] = value;
        status |= flags;
        if lane < 2 {
            lower_status |= flags;
        }
    }
    (output, lower_status, status)
}

fn before(fixture: &Fixture, source: [u32; 8], rounding: u64) -> Frame {
    let mut before = state(fixture);
    before.gpr[3] = 0x2000;
    before.q[3] = dwords(source[..4].try_into().unwrap());
    before.q[19] = dwords(source[4..].try_into().unwrap());
    before.mxcsr = (before.mxcsr & !0x6000) | rounding;
    before
}

fn expected_frame(
    before: &Frame,
    length: usize,
    vex: bool,
    wide: bool,
    output: [u32; 4],
    status: u64,
    precise: bool,
) -> Frame {
    let mut expected = finish(before, length);
    expected.q[2] = dwords([output[0], output[1], 0, 0]);
    if vex {
        expected.q[18] = if wide {
            dwords([output[2], output[3], 0, 0])
        } else {
            [0; 16]
        };
    }
    if precise {
        expected.mxcsr |= status;
    }
    expected
}

fn cases(
    before: &Frame,
    truncate: bool,
    output: [u32; 4],
    lower_status: u64,
    status: u64,
    precise: bool,
) -> Vec<(Vec<u8>, Frame)> {
    let (legacy, narrow, wide) = if truncate {
        (vec![0x66, 0x0f, 0xe6], 0xf9, 0xfd)
    } else {
        (vec![0xf2, 0x0f, 0xe6], 0xfb, 0xff)
    };
    let mut result = Vec::new();
    for (vex, upper, prefix) in [(false, false, 0), (true, false, narrow), (true, true, wide)] {
        for memory in [false, true] {
            let modrm = if memory { 0x13 } else { 0xd3 };
            let mut bytes = if vex {
                vec![0xc5, prefix, 0xe6, modrm]
            } else {
                let mut bytes = legacy.clone();
                bytes.push(modrm);
                bytes
            };
            let frame = expected_frame(
                before,
                bytes.len(),
                vex,
                upper,
                if upper {
                    output
                } else {
                    [output[0], output[1], 0, 0]
                },
                if upper { status } else { lower_status },
                precise,
            );
            result.push((std::mem::take(&mut bytes), frame));
        }
    }
    result
}

#[test]
fn packed_integer_conversions_cover_rounding_bounds_and_status() {
    for precise in [false, true] {
        let compile_target = if precise {
            Fixture::precise_round()
        } else {
            target()
        };
        for source in inputs() {
            for truncate in [false, true] {
                for rounding in [0, 0x2000, 0x4000, 0x6000] {
                    let (output, lower_status, status) = expected(source, rounding, truncate);
                    let mut fixture = Fixture::new(CAPACITY);
                    fixture.write_bytes(0x2000, &dword_bytes(source));
                    let mut before = before(&fixture, source, rounding);
                    if !precise {
                        before.fpcr = Fixture::mxcsr_fpcr(before.fpcr, before.mxcsr);
                    }
                    for (bytes, expected) in
                        cases(&before, truncate, output, lower_status, status, precise)
                    {
                        execute_integer(&mut fixture, &before, &bytes, &expected, compile_target);
                    }
                }
            }
        }
    }
}

#[test]
fn every_packed_integer_conversion_brk_has_original_or_complete_state() {
    let source = inputs()[0];
    for precise in [false, true] {
        let compile_target = if precise {
            Fixture::precise_round()
        } else {
            target()
        };
        for truncate in [false, true] {
            let (output, lower_status, status) = expected(source, 0, truncate);
            let mut fixture = Fixture::new(CAPACITY);
            fixture.write_bytes(0x2000, &dword_bytes(source));
            let before = before(&fixture, source, 0);
            for (bytes, expected) in cases(&before, truncate, output, lower_status, status, precise)
            {
                every_integer_brk(
                    &mut fixture,
                    &bytes,
                    &before,
                    &expected,
                    &dword_bytes(source),
                    compile_target,
                );
            }
        }
    }
}

#[test]
fn packed_integer_snan_fault_does_not_publish_either_half() {
    let source = inputs()[1];
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = before(&fixture, source, 0);
    before.mxcsr &= !0x80;
    let bytes = [0xc5, 0xff, 0xe6, 0xd3];
    let code = fixture.precise_round_code(PC, &bytes);
    let mut actual = before.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("unmasked PD2DQ SNaN did not fault")
    };
    assert_eq!(fault.signal(), libc::SIGFPE);
    let mut expected = before;
    expected.exit = ExitKind::X64InvalidOperation.encode(bytes.len() as u8);
    assert!(same_native(&actual, &expected));
}
