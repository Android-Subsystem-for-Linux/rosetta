use super::*;

fn encoding(kind: DivideKind, width: usize, memory: bool) -> Vec<u8> {
    let mut bytes = if width == 2 {
        vec![0x66]
    } else if width == 8 {
        vec![0x48]
    } else {
        Vec::new()
    };
    let modrm = match (kind, memory) {
        (DivideKind::Unsigned, false) => 0xf3,
        (DivideKind::Signed, false) => 0xfb,
        (DivideKind::Unsigned, true) => 0x31,
        (DivideKind::Signed, true) => 0x39,
    };
    bytes.extend([if width == 1 { 0xf6 } else { 0xf7 }, modrm]);
    bytes
}

fn dividends(width: usize) -> Vec<(u64, u64)> {
    if width == 1 {
        return [
            0, 1, 0x7f, 0x80, 0xff, 0x100, 0x1234, 0x8000, 0xffff, 0xdead,
        ]
        .into_iter()
        .map(|low| (low, 0))
        .collect();
    }
    let sign = 1u64 << (width * 8 - 1);
    let mut cases = Vec::new();
    for high in [0, 1, sign, u64::MAX] {
        for low in [0, 1, sign, u64::MAX, DATA] {
            cases.push((low, high));
        }
    }
    cases
}

#[test]
fn register_divisors_cover_results_and_every_divide_error() {
    let mut fixture = Fixture::new(CAPACITY);
    let (mut success, mut errors) = (0, 0);
    for kind in [DivideKind::Unsigned, DivideKind::Signed] {
        for width in [1, 2, 4, 8] {
            let bytes = encoding(kind, width, false);
            let code = fixture.code(PC, &bytes);
            for (low, high) in dividends(width) {
                for divisor in [
                    0,
                    1,
                    2,
                    3,
                    0x7f,
                    0x80,
                    0x8000,
                    0x7fff_ffff,
                    0x8000_0000,
                    0x8000_0000_0000_0000,
                    0xdead_beef,
                    u64::MAX,
                ] {
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[0] = if width == 1 {
                        (DATA & !0xffff) | low
                    } else {
                        low
                    };
                    before.gpr[2] = high;
                    before.gpr[3] = divisor;
                    before.flags = 0xed7;
                    let result = divide(kind, width, low, high, divisor);
                    let mut state = before.clone();
                    let stop = fixture.execute(&code, &mut state);
                    if let Some(result) = result {
                        let mut after = before.clone();
                        apply_division(&mut after, &result, width);
                        after = finish(after, bytes.len());
                        assert_eq!(
                            stop,
                            Stop::Boundary(ExitKind::Fallthrough),
                            "{kind:?} width={width} low={low:#x} high={high:#x} divisor={divisor:#x}"
                        );
                        assert_eq!(
                            state, after,
                            "{kind:?} width={width} low={low:#x} high={high:#x} divisor={divisor:#x}"
                        );
                        success += 1;
                    } else {
                        let Stop::Fault(fault) = stop else {
                            panic!(
                                "{kind:?} width={width} low={low:#x} high={high:#x} divisor={divisor:#x}: {stop:?}"
                            )
                        };
                        assert_eq!(fault.signal(), libc::SIGFPE);
                        assert_eq!(fault.code(), linux_raw_sys::general::FPE_INTDIV as i32);
                        assert_eq!(fault.address(), PC);
                        assert_eq!(fault.native_pc, None);
                        assert_eq!(fault.syndrome, None);
                        let mut after = before.clone();
                        after.exit = ExitKind::X64DivideError.encode(bytes.len() as u8);
                        assert_eq!(
                            state, after,
                            "{kind:?} width={width} low={low:#x} high={high:#x} divisor={divisor:#x}"
                        );
                        errors += 1;
                    }
                }
            }
        }
    }
    assert!(success > 0 && errors > 0);
    eprintln!("x64 division: {success} results, {errors} divide errors");
}

#[test]
fn memory_divisors_are_read_before_results_or_divide_errors() {
    let mut fixture = Fixture::new(CAPACITY);
    const SLOT: usize = 0x5000;
    for kind in [DivideKind::Unsigned, DivideKind::Signed] {
        for width in [1, 2, 4, 8] {
            for divisor in [0u64, 1, 3, 0xff] {
                let bytes = encoding(kind, width, true);
                let code = fixture.code(PC, &bytes);
                fixture.write_bytes(SLOT, &divisor.to_le_bytes()[..width]);
                let (low, high) = (10, 0);
                let mut before = fixture.state(PC, STACK);
                before.gpr[0] = low;
                before.gpr[1] = SLOT as u64;
                before.gpr[2] = high;
                before.flags = 0xed7;
                let result = divide(kind, width, low, high, divisor);
                let mut state = before.clone();
                let stop = fixture.execute(&code, &mut state);
                if let Some(result) = result {
                    let mut after = before.clone();
                    apply_division(&mut after, &result, width);
                    after = finish(after, bytes.len());
                    assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
                    assert_eq!(state, after, "{kind:?} width={width} divisor={divisor}");
                } else {
                    let Stop::Fault(fault) = stop else {
                        panic!("{kind:?} width={width} divisor={divisor}: {stop:?}")
                    };
                    assert_eq!(fault.signal(), libc::SIGFPE);
                    assert_eq!(fault.code(), linux_raw_sys::general::FPE_INTDIV as i32);
                    assert_eq!(fault.address(), PC);
                    let mut after = before.clone();
                    after.exit = ExitKind::X64DivideError.encode(bytes.len() as u8);
                    assert_eq!(state, after);
                }
                assert_eq!(
                    &fixture.bytes()[SLOT..SLOT + width],
                    &divisor.to_le_bytes()[..width]
                );
            }
        }
    }
}

#[test]
fn division_preserves_the_incoming_deferred_condition() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [DivideKind::Unsigned, DivideKind::Signed] {
        let mut bytes = encoding(kind, 8, false);
        bytes.extend([0x0f, 0x92, 0xc3]);
        let code = fixture.code(PC, &bytes);
        let mut before = fixture.state(PC, STACK);
        before.gpr[0] = 10;
        before.gpr[2] = 1;
        before.gpr[3] = 3;
        before.flags = 0x202;
        before.deferred = [
            0,
            1,
            u64::from(u32::MAX),
            crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
        ];
        let result = divide(kind, 8, 10, 1, 3).unwrap();
        let mut after = before.clone();
        apply_division(&mut after, &result, 8);
        after.materialize_flags().unwrap();
        write_width(&mut after, 3, 1, 1);
        after = finish(after, bytes.len());
        let mut state = before;
        assert_eq!(
            fixture.execute(&code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state, after, "{kind:?}");
    }
}
