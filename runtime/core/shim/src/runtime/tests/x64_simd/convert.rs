//! CVTSS2SD 的精确数值、NaN payload、MXCSR 和提交点。
use super::*;

struct Conversion {
    name: &'static str,
    input: u32,
    output: u64,
    invalid: bool,
}

const CASES: &[Conversion] = &[
    Conversion {
        name: "+0",
        input: 0,
        output: 0,
        invalid: false,
    },
    Conversion {
        name: "-0",
        input: 0x8000_0000,
        output: 0x8000_0000_0000_0000,
        invalid: false,
    },
    Conversion {
        name: "+1",
        input: 0x3f80_0000,
        output: 0x3ff0_0000_0000_0000,
        invalid: false,
    },
    Conversion {
        name: "-1",
        input: 0xbf80_0000,
        output: 0xbff0_0000_0000_0000,
        invalid: false,
    },
    Conversion {
        name: "subnormal",
        input: 1,
        output: 0x36a0_0000_0000_0000,
        invalid: false,
    },
    Conversion {
        name: "+inf",
        input: 0x7f80_0000,
        output: 0x7ff0_0000_0000_0000,
        invalid: false,
    },
    Conversion {
        name: "-inf",
        input: 0xff80_0000,
        output: 0xfff0_0000_0000_0000,
        invalid: false,
    },
    Conversion {
        name: "qnan",
        input: 0x7fc1_2345,
        output: 0x7ff8_2468_a000_0000,
        invalid: false,
    },
    Conversion {
        name: "snan",
        input: 0x7f81_2345,
        output: 0x7ff8_2468_a000_0000,
        invalid: true,
    },
    Conversion {
        name: "-snan",
        input: 0xff81_2345,
        output: 0xfff8_2468_a000_0000,
        invalid: true,
    },
];

fn precise_target() -> crate::target::Target {
    target()
        .with_x64_fast_nan(false)
        .with_x64_fast_round(crate::target::X64FastRound::Precise)
}

fn expected(before: &Frame, length: usize, case: &Conversion, precise: bool) -> Frame {
    let mut after = finish(before, length);
    after.q[3][..8].copy_from_slice(&case.output.to_le_bytes());
    if precise && case.invalid {
        after.mxcsr |= 1;
    }
    after
}

fn conversion_encoding(memory: bool) -> Vec<u8> {
    encoding(
        Some(0xf3),
        0x5a,
        3,
        if memory { 3 } else { 7 },
        memory,
        false,
    )
}

#[test]
fn widening_preserves_the_high_lane_and_exact_independent_bit_patterns() {
    for case in CASES {
        for memory in [false, true] {
            for precise in [true, false] {
                let mut fixture = Fixture::new(CAPACITY);
                let bytes = conversion_encoding(memory);
                let code = fixture.publish(Fixture::artifact(
                    PC,
                    &bytes,
                    if precise { precise_target() } else { target() },
                ));
                fixture.write_bytes(SLOT as usize, &case.input.to_le_bytes());
                let mut before = state(&fixture);
                before.q[7][..4].copy_from_slice(&case.input.to_le_bytes());
                let expected = expected(&before, bytes.len(), case, precise);
                let mut actual = before;
                assert_eq!(
                    fixture.execute(&code, &mut actual),
                    Stop::Boundary(ExitKind::Fallthrough),
                    "{} memory={memory} precise={precise}",
                    case.name
                );
                assert_eq!(
                    native(actual),
                    native(expected),
                    "{} memory={memory} precise={precise}",
                    case.name
                );
            }
        }
    }
}

struct NarrowConversion {
    name: &'static str,
    input: u64,
    output: u32,
    status: u64,
    rounding: u64,
}

const NARROW_CASES: &[NarrowConversion] = &[
    NarrowConversion {
        name: "+0",
        input: 0,
        output: 0,
        status: 0,
        rounding: 0,
    },
    NarrowConversion {
        name: "-1",
        input: 0xbff0_0000_0000_0000,
        output: 0xbf80_0000,
        status: 0,
        rounding: 0,
    },
    NarrowConversion {
        name: "exact subnormal",
        input: 0x3800_0000_0000_0000,
        output: 0x0040_0000,
        status: 0,
        rounding: 0,
    },
    NarrowConversion {
        name: "qnan payload",
        input: 0x7ff8_1234_5678_9abc,
        output: 0x7fc0_91a2,
        status: 0,
        rounding: 0,
    },
    NarrowConversion {
        name: "snan payload",
        input: 0x7ff0_1234_5678_9abc,
        output: 0x7fc0_91a2,
        status: 1,
        rounding: 0,
    },
    NarrowConversion {
        name: "-snan payload",
        input: 0xfff0_1234_5678_9abc,
        output: 0xffc0_91a2,
        status: 1,
        rounding: 0,
    },
    NarrowConversion {
        name: "nearest tie",
        input: 0x3ff0_0000_1000_0000,
        output: 0x3f80_0000,
        status: 0x20,
        rounding: 0,
    },
    NarrowConversion {
        name: "above tie",
        input: 0x3ff0_0000_1000_0001,
        output: 0x3f80_0001,
        status: 0x20,
        rounding: 0,
    },
    NarrowConversion {
        name: "toward positive",
        input: 0x3ff0_0000_1000_0000,
        output: 0x3f80_0001,
        status: 0x20,
        rounding: 0x4000,
    },
    NarrowConversion {
        name: "toward negative",
        input: 0xbff0_0000_1000_0000,
        output: 0xbf80_0001,
        status: 0x20,
        rounding: 0x2000,
    },
    NarrowConversion {
        name: "toward zero",
        input: 0x3ff0_0000_1000_0000,
        output: 0x3f80_0000,
        status: 0x20,
        rounding: 0x6000,
    },
    NarrowConversion {
        name: "overflow",
        input: 0x7fef_ffff_ffff_ffff,
        output: 0x7f80_0000,
        status: 0x28,
        rounding: 0,
    },
    NarrowConversion {
        name: "underflow",
        input: 0x3690_0000_0000_0000,
        output: 0,
        status: 0x30,
        rounding: 0,
    },
];

fn narrow_expected(
    before: &Frame,
    length: usize,
    vex: bool,
    case: &NarrowConversion,
    precise: bool,
) -> Frame {
    let mut after = finish(before, length);
    if precise {
        let native_rounding = match case.rounding {
            0 => 0,
            0x2000 => 2,
            0x4000 => 1,
            0x6000 => 3,
            _ => unreachable!("x64 rounding mode"),
        };
        after.fpcr = (before.fpcr & !0x00c0_0000) | (native_rounding << 22);
        after.mxcsr |= case.status;
    }
    if vex {
        after.q[2] = before.q[1];
        after.q[18] = [0; 16];
    }
    after.q[2][..4].copy_from_slice(&case.output.to_le_bytes());
    after
}

fn narrow_before(fixture: &Fixture, vex: bool, case: &NarrowConversion, precise: bool) -> Frame {
    let mut before = state(fixture);
    before.q[3][..8].copy_from_slice(&case.input.to_le_bytes());
    before.mxcsr = (before.mxcsr & !0x6000) | case.rounding;
    if !precise {
        before.fpcr = Fixture::mxcsr_fpcr(before.fpcr, before.mxcsr);
    }
    if vex {
        before.q[18] = [0xa5; 16];
    }
    before
}

#[test]
fn narrowing_preserves_payload_rounding_and_fp_status() {
    for case in NARROW_CASES {
        for vex in [false, true] {
            for memory in [false, true] {
                for precise in [true, false] {
                    let mut fixture = Fixture::new(CAPACITY);
                    let bytes = if vex {
                        vec![0xc5, 0xf3, 0x5a, if memory { 0x13 } else { 0xd3 }]
                    } else {
                        vec![0xf2, 0x0f, 0x5a, if memory { 0x13 } else { 0xd3 }]
                    };
                    fixture.write_bytes(SLOT as usize, &case.input.to_le_bytes());
                    let before = narrow_before(&fixture, vex, case, precise);
                    let expected = narrow_expected(&before, bytes.len(), vex, case, precise);
                    let code = fixture.publish(Fixture::artifact(
                        PC,
                        &bytes,
                        if precise { precise_target() } else { target() },
                    ));
                    let mut actual = before;
                    assert_eq!(
                        fixture.execute(&code, &mut actual),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{} vex={vex} memory={memory} precise={precise}",
                        case.name
                    );
                    assert_eq!(
                        native(actual),
                        native(expected),
                        "{} vex={vex} memory={memory} precise={precise}",
                        case.name
                    );
                }
            }
        }
    }
}

#[test]
fn narrowing_unmasked_snan_preserves_the_original_instruction() {
    let case = &NARROW_CASES[4];
    for vex in [false, true] {
        for memory in [false, true] {
            let mut fixture = Fixture::new(CAPACITY);
            let bytes = if vex {
                vec![0xc5, 0xf3, 0x5a, if memory { 0x13 } else { 0xd3 }]
            } else {
                vec![0xf2, 0x0f, 0x5a, if memory { 0x13 } else { 0xd3 }]
            };
            fixture.write_bytes(SLOT as usize, &case.input.to_le_bytes());
            let mut before = narrow_before(&fixture, vex, case, true);
            before.mxcsr &= !0x80;
            let code = fixture.publish(Fixture::artifact(PC, &bytes, precise_target()));
            let mut actual = before.clone();
            let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
                panic!("unmasked SNaN did not fault")
            };
            assert_eq!(
                (fault.signal(), fault.code(), fault.address()),
                (libc::SIGFPE, linux_raw_sys::general::FPE_FLTINV as i32, PC)
            );
            let mut expected = before;
            expected.exit = ExitKind::X64InvalidOperation.encode(bytes.len() as u8);
            assert_eq!(actual, expected);
        }
    }
}

#[test]
fn narrowing_brk_points_and_memory_faults_are_exact() {
    let case = &NARROW_CASES[7];
    for memory in [false, true] {
        for precise in [true, false] {
            let bytes = vec![0xc5, 0xf3, 0x5a, if memory { 0x13 } else { 0xd3 }];
            let artifact = Fixture::artifact(
                PC,
                &bytes,
                if precise { precise_target() } else { target() },
            );
            let mut fixture = Fixture::new(CAPACITY);
            fixture.write_bytes(SLOT as usize, &case.input.to_le_bytes());
            let before = narrow_before(&fixture, true, case, precise);
            let expected = narrow_expected(&before, bytes.len(), true, case, precise);
            fixture.every_word_matches_boundary(
                &artifact,
                BoundaryOptions::native_fp("narrowing").verify_completion(),
                |_| BoundarySnapshot::registers(before.clone(), expected.clone()),
            );
        }
    }

    let bytes = [0xc5, 0xf3, 0x5a, 0x13];
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = narrow_before(&fixture, true, case, false);
    before.gpr[3] = CAPACITY as u64 - 2;
    let code = fixture.code(PC, &bytes);
    let mut actual = before.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("out-of-window narrowing did not fault")
    };
    assert_eq!(fault.signal(), libc::SIGSEGV);
    assert_eq!(actual, before);
}

#[test]
fn unmasked_snan_faults_before_either_result_or_ie_commits() {
    for memory in [false, true] {
        let case = &CASES[8];
        let mut fixture = Fixture::new(CAPACITY);
        let bytes = conversion_encoding(memory);
        let code = fixture.publish(Fixture::artifact(PC, &bytes, precise_target()));
        fixture.write_bytes(SLOT as usize, &case.input.to_le_bytes());
        let mut before = state(&fixture);
        before.q[7][..4].copy_from_slice(&case.input.to_le_bytes());
        before.mxcsr &= !0x80;
        let mut actual = before.clone();
        let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
            panic!("unmasked SNaN did not fault")
        };
        assert_eq!(
            (fault.signal(), fault.code(), fault.address()),
            (libc::SIGFPE, linux_raw_sys::general::FPE_FLTINV as i32, PC)
        );
        let mut expected = before;
        expected.exit = ExitKind::X64InvalidOperation.encode(bytes.len() as u8);
        assert_eq!(actual, expected);
    }
}

#[test]
fn memory_conversion_faults_and_commit_points_are_exact() {
    let case = &CASES[7];
    for precise in [true, false] {
        let mut fixture = Fixture::new(CAPACITY);
        let bytes = conversion_encoding(true);
        let artifact = Fixture::artifact(
            PC,
            &bytes,
            if precise { precise_target() } else { target() },
        );
        fixture.write_bytes(SLOT as usize, &case.input.to_le_bytes());
        fixture.trap_memory_commit_points(&artifact, FrameCompare::Exact, |fixture| {
            let before = state(fixture);
            let after = expected(&before, bytes.len(), case, precise);
            (before, after)
        });
    }

    let bytes = conversion_encoding(true);
    let mut fixture = Fixture::new(CAPACITY);
    let code = fixture.code(PC, &bytes);
    let mut before = state(&fixture);
    before.gpr[3] = CAPACITY as u64 - 2;
    let mut actual = before.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("out-of-window conversion did not fault")
    };
    assert_eq!(fault.signal(), libc::SIGSEGV);
    assert_eq!(actual, before);
}

#[test]
fn self_conversion_traps_never_reinterpret_the_overwritten_destination() {
    let case = &CASES[8];
    let bytes = encoding(Some(0xf3), 0x5a, 3, 3, false, false);
    for precise in [true, false] {
        let artifact = Fixture::artifact(
            PC,
            &bytes,
            if precise { precise_target() } else { target() },
        );
        let mut fixture = Fixture::new(CAPACITY);
        fixture.every_word_matches_boundary(
            &artifact,
            BoundaryOptions::native_fp("self-convert").verify_completion(),
            |fixture| {
                let mut before = state(fixture);
                before.q[3][..4].copy_from_slice(&case.input.to_le_bytes());
                let after = expected(&before, bytes.len(), case, precise);
                BoundarySnapshot::registers(before, after)
            },
        );
    }
}
