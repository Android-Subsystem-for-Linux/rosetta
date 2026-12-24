//! x87 二元算术的精确 80 位结果、精度控制与特殊值。
use super::x64_fixture::Fixture;
use super::x87_stack::{CAPACITY, after, execute, input, pop, set_slot};
use crate::{ir::ExitKind, runtime::Stop};
use linux_raw_sys::general::{FPE_FLTDIV, FPE_FLTINV, FPE_FLTOVF, FPE_FLTRES, FPE_FLTUND};

fn tag(low: u64, high: u64) -> u64 {
    match high & 0x7fff {
        0 if low == 0 => 1,
        0 => 2,
        0x7fff => 2,
        _ => 0,
    }
}

fn binary_case(bytes: &[u8], result: (u64, u64), rounding: u64, precision: u64) {
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = input(&fixture);
    before.x87_status =
        (before.x87_status & !((3 << 10) | (3 << 8))) | (rounding << 10) | (precision << 8);
    set_slot(&mut before, 0, 0x8000_0000_0000_0000, 0x3fff, 0);
    set_slot(&mut before, 1, 0x8000_0000_0000_0000, 0x4000, 0);
    let actual = execute(&mut fixture, bytes, &before);
    let mut expected = after(&before, bytes.len());
    let pop_result = matches!(bytes[0], 0xde);
    let destination = usize::from(matches!(bytes[0], 0xdc | 0xde));
    set_slot(
        &mut expected,
        destination,
        result.0,
        result.1,
        tag(result.0, result.1),
    );
    if pop_result {
        pop(&mut expected);
    }
    assert_eq!(actual, expected, "bytes={bytes:02x?}");
}

#[test]
fn register_forms_execute_in_the_decoded_direction() {
    for (bytes, result) in [
        (&[0xd8, 0xc1][..], (0xc000_0000_0000_0000, 0x4000)),
        (&[0xdc, 0xc1][..], (0xc000_0000_0000_0000, 0x4000)),
        (&[0xde, 0xc1][..], (0xc000_0000_0000_0000, 0x4000)),
        (&[0xd8, 0xe1][..], (0x8000_0000_0000_0000, 0xbfff)),
        (&[0xd8, 0xe9][..], (0x8000_0000_0000_0000, 0x3fff)),
        (&[0xdc, 0xe9][..], (0x8000_0000_0000_0000, 0x3fff)),
        (&[0xde, 0xe1][..], (0x8000_0000_0000_0000, 0xbfff)),
        (&[0xde, 0xe9][..], (0x8000_0000_0000_0000, 0x3fff)),
        (&[0xd8, 0xc9][..], (0x8000_0000_0000_0000, 0x4000)),
        (&[0xde, 0xc9][..], (0x8000_0000_0000_0000, 0x4000)),
        (&[0xd8, 0xf1][..], (0x8000_0000_0000_0000, 0x3ffe)),
        (&[0xd8, 0xf9][..], (0x8000_0000_0000_0000, 0x4000)),
        (&[0xde, 0xf1][..], (0x8000_0000_0000_0000, 0x3ffe)),
        (&[0xde, 0xf9][..], (0x8000_0000_0000_0000, 0x4000)),
    ] {
        binary_case(bytes, result, 0, 3);
    }
}

#[test]
fn precision_control_rounds_the_same_exact_sum() {
    for (precision, rounding, high, status) in [
        (3, 0, 0x4000, 0),
        (2, 0, 0x4000, 0),
        (0, 0, 0x4000, 0x20_u64 << 16),
        (0, 2, 0x4000, (0x20_u64 << 16) | (1 << 25)),
        (0, 3, 0x4000, 0x20_u64 << 16),
    ] {
        let mut fixture = Fixture::new(CAPACITY);
        let mut before = input(&fixture);
        before.x87_status =
            (before.x87_status & !((3 << 10) | (3 << 8))) | (rounding << 10) | (precision << 8);
        set_slot(&mut before, 0, 0x8000_0000_0000_0000, 0x3fff, 0);
        set_slot(&mut before, 1, 0x8000_0100_0000_0000, 0x3fff, 0);
        let actual = execute(&mut fixture, &[0xd8, 0xc1], &before);
        let mut expected = after(&before, 2);
        expected.x87_status = (expected.x87_status & !((0x20_u64 << 16) | (1 << 25))) | status;
        let low = if precision == 0 && rounding == 2 {
            0x8000_0100_0000_0000
        } else if precision != 0 {
            0x8000_0080_0000_0000
        } else {
            0x8000_0000_0000_0000
        };
        set_slot(&mut expected, 0, low, high, 0);
        assert_eq!(
            actual, expected,
            "precision={precision} rounding={rounding}"
        );
    }
}

#[test]
fn special_values_report_invalid_divide_by_zero_and_signed_zero() {
    for (bytes, left, right, result, pending) in [
        (
            &[0xd8, 0xf1][..],
            (0_u64, 0_u64),
            (0_u64, 0_u64),
            (0xc000_0000_0000_0000, 0xffff),
            1_u64,
        ),
        (
            &[0xd8, 0xf1][..],
            (0x8000_0000_0000_0000, 0x3fff),
            (0_u64, 0_u64),
            (0x8000_0000_0000_0000, 0x7fff),
            4_u64,
        ),
        (
            &[0xd8, 0xc9][..],
            (0x8000_0000_0000_0000, 0x7fff),
            (0_u64, 0_u64),
            (0xc000_0000_0000_0000, 0xffff),
            1_u64,
        ),
        (
            &[0xd8, 0xc1][..],
            (0x8000_0000_0000_0000, 0x7fff),
            (0x8000_0000_0000_0000, 0xffff),
            (0xc000_0000_0000_0000, 0xffff),
            1_u64,
        ),
    ] {
        let mut fixture = Fixture::new(CAPACITY);
        let mut before = input(&fixture);
        set_slot(&mut before, 0, left.0, left.1, tag(left.0, left.1));
        set_slot(&mut before, 1, right.0, right.1, tag(right.0, right.1));
        let actual = execute(&mut fixture, bytes, &before);
        let mut expected = after(&before, 2);
        expected.x87_status |= pending << 16;
        expected.x87_status &= !(1 << 25);
        set_slot(
            &mut expected,
            0,
            result.0,
            result.1,
            tag(result.0, result.1),
        );
        assert_eq!(actual, expected, "bytes={bytes:02x?}");
    }
}

#[test]
fn fwait_delivers_pending_unmasked_x87_exceptions_at_its_rip() {
    const INVALID: u64 = 1;
    const DENORMAL: u64 = 1 << 1;
    const DIVIDE_BY_ZERO: u64 = 1 << 2;
    const OVERFLOW: u64 = 1 << 3;
    const UNDERFLOW: u64 = 1 << 4;
    const INEXACT: u64 = 1 << 5;
    let mut fixture = Fixture::new(CAPACITY);
    let state = input(&fixture);
    let code = fixture.code(state.pc, &[0x9b]);

    for (pending, unmasked) in [(0, DIVIDE_BY_ZERO), (DIVIDE_BY_ZERO, 0)] {
        let mut before = state.clone();
        before.x87_status = (before.x87_status | (pending << 16)) & !unmasked;
        let mut actual = before.clone();
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(actual, after(&before, 1));
    }

    for (pending, kind, code_number) in [
        (
            INVALID | DIVIDE_BY_ZERO,
            ExitKind::X64InvalidOperation,
            FPE_FLTINV,
        ),
        (
            DIVIDE_BY_ZERO | OVERFLOW,
            ExitKind::X64DivideByZero,
            FPE_FLTDIV,
        ),
        (OVERFLOW | DENORMAL, ExitKind::X64Overflow, FPE_FLTOVF),
        (DENORMAL, ExitKind::X64Underflow, FPE_FLTUND),
        (UNDERFLOW | INEXACT, ExitKind::X64Underflow, FPE_FLTUND),
        (INEXACT, ExitKind::X64InexactResult, FPE_FLTRES),
    ] {
        let mut before = state.clone();
        before.x87_status = (before.x87_status | (pending << 16)) & !pending;
        let mut actual = before.clone();
        let stop = fixture.execute(&code, &mut actual);
        let Stop::Fault(fault) = stop else {
            panic!("FWAIT had pending flags {pending:#x}, but stopped with {stop:?}");
        };
        assert_eq!(
            (fault.signal(), fault.code(), fault.address()),
            (libc::SIGFPE, code_number as i32, before.pc)
        );
        before.exit = kind.encode(1);
        assert_eq!(actual, before);
    }
}

#[test]
fn unmasked_x87_helper_faults_report_exact_si_code() {
    let mut fixture = Fixture::new(CAPACITY);
    // 1. FDIV 1.0 / 0.0 未屏蔽 ZE -> FPE_FLTDIV。
    let mut before = input(&fixture);
    before.x87_status &= !(1 << 2);
    set_slot(&mut before, 0, 0x8000_0000_0000_0000, 0x3fff, 0);
    set_slot(&mut before, 1, 0, 0, 1);
    let code = fixture.code(before.pc, &[0xd8, 0xf1]);
    let mut actual = before.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("unmasked x87 divide-by-zero did not fault")
    };
    assert_eq!(
        (fault.signal(), fault.code()),
        (libc::SIGFPE, FPE_FLTDIV as i32)
    );
    assert_eq!(actual.exit, ExitKind::X64DivideByZero.encode(2));

    // 2. FMUL 2^10000 * 2^10000 未屏蔽 OE -> FPE_FLTOVF。
    let mut before = input(&fixture);
    before.x87_status &= !(1 << 3);
    set_slot(&mut before, 0, 0x8000_0000_0000_0000, 0x3fff + 10000, 0);
    set_slot(&mut before, 1, 0x8000_0000_0000_0000, 0x3fff + 10000, 0);
    let code = fixture.code(before.pc, &[0xd8, 0xc9]);
    let mut actual = before.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("unmasked x87 overflow did not fault")
    };
    assert_eq!(
        (fault.signal(), fault.code()),
        (libc::SIGFPE, FPE_FLTOVF as i32)
    );
    assert_eq!(actual.exit, ExitKind::X64Overflow.encode(2));

    // 3. FMUL 2^-10000 * 2^-10000 未屏蔽 UE -> FPE_FLTUND。
    let mut before = input(&fixture);
    before.x87_status &= !(1 << 4);
    set_slot(&mut before, 0, 0x8000_0000_0000_0000, 0x3fff - 10000, 0);
    set_slot(&mut before, 1, 0x8000_0000_0000_0000, 0x3fff - 10000, 0);
    let code = fixture.code(before.pc, &[0xd8, 0xc9]);
    let mut actual = before.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("unmasked x87 underflow did not fault")
    };
    assert_eq!(
        (fault.signal(), fault.code()),
        (libc::SIGFPE, FPE_FLTUND as i32)
    );
    assert_eq!(actual.exit, ExitKind::X64Underflow.encode(2));

    // 4. FDIV 1.0 / 3.0 未屏蔽 PE -> FPE_FLTRES。
    let mut before = input(&fixture);
    before.x87_status &= !(1 << 5);
    set_slot(&mut before, 0, 0x8000_0000_0000_0000, 0x3fff, 0);
    set_slot(&mut before, 1, 0xc000_0000_0000_0000, 0x4000, 0);
    let code = fixture.code(before.pc, &[0xd8, 0xf1]);
    let mut actual = before.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("unmasked x87 inexact did not fault")
    };
    assert_eq!(
        (fault.signal(), fault.code()),
        (libc::SIGFPE, FPE_FLTRES as i32)
    );
    assert_eq!(actual.exit, ExitKind::X64InexactResult.encode(2));
}
