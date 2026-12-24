//! 整数除法的商/余数、#DE、128 位被除数与精确恢复。
use super::x64_fixture::{
    DEFERRED_SUB, Fixture,
    boundary::{BoundaryOptions, BoundarySnapshot},
    encode::unary_group,
    finish,
    guard::{FaultCase, FaultPage},
    write_slot, write_width,
};
use super::*;
use crate::ir::DivideKind;

const PC: u64 = 0x4000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const SLOT: usize = 0x5000;
const DATA: u64 = 0x1122_3344_5566_7788;

#[derive(Clone, Copy, Debug)]
struct Division {
    quotient: u64,
    remainder: u64,
}

fn encoding(kind: DivideKind, width: usize, memory: bool) -> Vec<u8> {
    let ext = if kind == DivideKind::Unsigned { 6 } else { 7 };
    unary_group(false, false, width, ext, if memory { 1 } else { 3 }, memory)
}

fn signed(value: u128, bits: usize) -> i128 {
    if bits == 128 {
        value as i128
    } else {
        let sign = 1u128 << (bits - 1);
        ((value ^ sign).wrapping_sub(sign)) as i128
    }
}

fn divide(kind: DivideKind, width: usize, low: u64, high: u64, divisor: u64) -> Option<Division> {
    let bits = width * 8;
    let mask = if bits == 64 {
        u64::MAX as u128
    } else {
        (1u128 << bits) - 1
    };
    let dividend = if width == 1 {
        u128::from(low & 0xffff)
    } else {
        ((u128::from(high) & mask) << bits) | (u128::from(low) & mask)
    };
    match kind {
        DivideKind::Unsigned => {
            let divisor = u128::from(divisor) & mask;
            if divisor == 0 {
                return None;
            }
            let quotient = dividend / divisor;
            if quotient > mask {
                return None;
            }
            Some(Division {
                quotient: quotient as u64,
                remainder: (dividend % divisor) as u64,
            })
        }
        DivideKind::Signed => {
            let dividend = signed(dividend, bits * 2);
            let divisor = signed(u128::from(divisor) & mask, bits);
            let quotient = dividend.checked_div(divisor)?;
            let minimum = -(1i128 << (bits - 1));
            let maximum = (1i128 << (bits - 1)) - 1;
            if quotient < minimum || quotient > maximum {
                return None;
            }
            Some(Division {
                quotient: quotient as u64,
                remainder: dividend.checked_rem(divisor)? as u64,
            })
        }
    }
}

fn apply_division(state: &mut Frame, division: Division, width: usize) {
    if width == 1 {
        write_width(
            state,
            0,
            (division.quotient & 0xff) | ((division.remainder & 0xff) << 8),
            2,
        );
    } else {
        write_width(state, 0, division.quotient, width);
        write_width(state, 2, division.remainder, width);
    }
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

fn assert_divide_error(
    stop: Stop,
    state: &Frame,
    before: &Frame,
    length: usize,
    check_empty_hardware: bool,
    details: &str,
) {
    let Stop::Fault(fault) = stop else {
        panic!("{details}: {stop:?}")
    };
    assert_eq!(fault.signal(), libc::SIGFPE, "{details}");
    assert_eq!(
        fault.code(),
        linux_raw_sys::general::FPE_INTDIV as i32,
        "{details}"
    );
    assert_eq!(fault.address(), PC, "{details}");
    if check_empty_hardware {
        assert_eq!(fault.native_pc, None, "{details}");
        assert_eq!(fault.syndrome, None, "{details}");
    }
    let mut after = before.clone();
    after.exit = ExitKind::X64DivideError.encode(length as u8);
    assert_eq!(state, &after, "{details}");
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
                    let mut state = before.clone();
                    let stop = fixture.execute(&code, &mut state);
                    let details = format!(
                        "{kind:?} width={width} low={low:#x} high={high:#x} divisor={divisor:#x}"
                    );
                    if let Some(result) = divide(kind, width, low, high, divisor) {
                        let mut after = before;
                        apply_division(&mut after, result, width);
                        assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough), "{details}");
                        assert_eq!(state, finish(after, PC, bytes.len()), "{details}");
                        success += 1;
                    } else {
                        assert_divide_error(stop, &state, &before, bytes.len(), true, &details);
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
    for kind in [DivideKind::Unsigned, DivideKind::Signed] {
        for width in [1, 2, 4, 8] {
            for divisor in [0u64, 1, 3, 0xff] {
                let bytes = encoding(kind, width, true);
                let code = fixture.code(PC, &bytes);
                fixture.write_bytes(SLOT, &divisor.to_le_bytes()[..width]);
                let mut before = fixture.state(PC, STACK);
                before.gpr[0] = 10;
                before.gpr[1] = SLOT as u64;
                before.gpr[2] = 0;
                before.flags = 0xed7;
                let mut state = before.clone();
                let stop = fixture.execute(&code, &mut state);
                let details = format!("{kind:?} width={width} divisor={divisor}");
                if let Some(result) = divide(kind, width, 10, 0, divisor) {
                    let mut after = before;
                    apply_division(&mut after, result, width);
                    assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough), "{details}");
                    assert_eq!(state, finish(after, PC, bytes.len()), "{details}");
                } else {
                    assert_divide_error(stop, &state, &before, bytes.len(), false, &details);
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
        before.deferred = DEFERRED_SUB;
        let result = divide(kind, 8, 10, 1, 3).unwrap();
        let mut after = before.clone();
        apply_division(&mut after, result, 8);
        after.materialize_flags().unwrap();
        write_width(&mut after, 3, 1, 1);
        after = finish(after, PC, bytes.len());
        let mut state = before;
        assert_eq!(
            fixture.execute(&code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state, after, "{kind:?}");
    }
}

#[derive(Clone, Copy)]
struct Case {
    name: &'static str,
    bytes: &'static [u8],
    kind: DivideKind,
    width: usize,
    memory: bool,
    low: u64,
    high: u64,
    divisor: u64,
}

const CASES: [Case; 5] = [
    Case {
        name: "unsigned-long",
        bytes: &[0x48, 0xf7, 0xf3],
        kind: DivideKind::Unsigned,
        width: 8,
        memory: false,
        low: 10,
        high: 1,
        divisor: 3,
    },
    Case {
        name: "signed-long",
        bytes: &[0x48, 0xf7, 0xfb],
        kind: DivideKind::Signed,
        width: 8,
        memory: false,
        low: 10,
        high: 1,
        divisor: 3,
    },
    Case {
        name: "signed-byte",
        bytes: &[0xf6, 0xfb],
        kind: DivideKind::Signed,
        width: 1,
        memory: false,
        low: 10,
        high: 0,
        divisor: 3,
    },
    Case {
        name: "unsigned-word",
        bytes: &[0xf7, 0xf3],
        kind: DivideKind::Unsigned,
        width: 4,
        memory: false,
        low: 10,
        high: 0,
        divisor: 3,
    },
    Case {
        name: "unsigned-memory-long",
        bytes: &[0x48, 0xf7, 0x31],
        kind: DivideKind::Unsigned,
        width: 8,
        memory: true,
        low: 10,
        high: 1,
        divisor: 3,
    },
];

fn prepare_recovery(fixture: &mut Fixture, case: Case) -> BoundarySnapshot {
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = case.low;
    before.gpr[1] = SLOT as u64;
    before.gpr[2] = case.high;
    before.gpr[3] = if case.memory { DATA } else { case.divisor };
    before.flags = 0x202;
    before.deferred = DEFERRED_SUB;
    let mut memory = fixture.bytes();
    if case.memory {
        write_slot(&mut memory, SLOT, case.divisor, case.width);
    }
    fixture.write_bytes(0, &memory);
    let result = divide(case.kind, case.width, case.low, case.high, case.divisor).unwrap();
    let mut after = before.clone();
    apply_division(&mut after, result, case.width);
    after.materialize_flags().unwrap();
    BoundarySnapshot::unchanged(before, finish(after, PC, case.bytes.len()), memory)
}

#[test]
fn every_reachable_division_word_restores_old_or_new_complete_state() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for case in CASES {
        let artifact = Fixture::artifact(PC, case.bytes, Fixture::x64_target(false));
        captured += fixture.every_word_matches_boundary(
            &artifact,
            BoundaryOptions::architectural(case.name),
            |fixture| prepare_recovery(fixture, case),
        );
    }
    eprintln!("x64 division BRK captured={captured}");
}

#[test]
fn late_divide_errors_preserve_destinations_and_only_materialize_old_flags() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [DivideKind::Unsigned, DivideKind::Signed] {
        let bytes = encoding(kind, 8, false);
        let code = fixture.code(PC, &bytes);
        let mut before = fixture.state(PC, STACK);
        before.gpr[0] = 10;
        before.gpr[2] = 1;
        before.gpr[3] = 1;
        before.flags = 0x202;
        before.deferred = DEFERRED_SUB;
        let mut state = before.clone();
        let stop = fixture.execute(&code, &mut state);
        let mut expected_before = before;
        expected_before.materialize_flags().unwrap();
        assert_divide_error(
            stop,
            &state,
            &expected_before,
            bytes.len(),
            false,
            &format!("{kind:?}"),
        );
    }
}

#[test]
fn memory_divisor_faults_preserve_dividend_destinations_and_allow_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [DivideKind::Unsigned, DivideKind::Signed] {
        for width in [1, 2, 4, 8] {
            let bytes = encoding(kind, width, true);
            let code = fixture.code(PC, &bytes);
            for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
                fixture.assert_memory_fault_and_retry(
                    &code,
                    FaultCase::load(SLOT, width, page, "divisor-load"),
                    |fixture| {
                        let mut before = fixture.state(PC, STACK);
                        before.gpr[0] = 10;
                        before.gpr[1] = SLOT as u64;
                        before.gpr[2] = 0;
                        before.flags = 0xed7;
                        let mut memory = fixture.bytes();
                        write_slot(&mut memory, SLOT, 3, width);
                        fixture.write_bytes(0, &memory);
                        (before, memory)
                    },
                    |fixture, before| {
                        let mut memory = fixture.bytes();
                        write_slot(&mut memory, SLOT, 3, width);
                        fixture.write_bytes(0, &memory);
                        let result = divide(kind, width, 10, 0, 3).unwrap();
                        let mut after = before.clone();
                        apply_division(&mut after, result, width);
                        (finish(after, PC, bytes.len()), memory)
                    },
                );
            }
        }
    }
}
