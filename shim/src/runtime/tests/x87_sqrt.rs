//! FSQRT 的整数开方、特殊值与三种精度控制。
use super::x64_fixture::Fixture;
use super::x87_stack::{CAPACITY, after, execute, input, set_slot};

fn sqrt_case(
    source: (u64, u64, u64),
    result: (u64, u64, u64),
    precision: u64,
    pending: u64,
    rounded_up: bool,
) {
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = input(&fixture);
    before.x87_status = (before.x87_status & !(3 << 8)) | (precision << 8);
    set_slot(&mut before, 0, source.0, source.1, source.2);
    let actual = execute(&mut fixture, &[0xd9, 0xfa], &before);
    let mut expected = after(&before, 2);
    expected.x87_status &= !((0x20_u64 << 16) | (1 << 25));
    expected.x87_status |= (pending << 16) | (u64::from(rounded_up) << 25);
    set_slot(&mut expected, 0, result.0, result.1, result.2);
    assert_eq!(
        actual.x87, expected.x87,
        "source={source:#x?} precision={precision}"
    );
    assert_eq!(
        actual.x87_status, expected.x87_status,
        "source={source:#x?} precision={precision}"
    );
    assert_eq!(
        actual, expected,
        "source={source:#x?} precision={precision}"
    );
}

#[test]
fn square_roots_use_exact_extended_precision() {
    for (source, result, precision, pending, rounded_up) in [
        (
            (0x8000_0000_0000_0000, 0x4001, 0),
            (0x8000_0000_0000_0000, 0x4000, 0),
            3,
            0,
            false,
        ),
        (
            (0x8000_0000_0000_0000, 0x4000, 0),
            (0xb504_f300_0000_0000, 0x3fff, 0),
            0,
            0x20,
            false,
        ),
        (
            (0x8000_0000_0000_0000, 0x4000, 0),
            (0xb504_f333_f9de_6800, 0x3fff, 0),
            2,
            0x20,
            true,
        ),
        (
            (0x8000_0000_0000_0000, 0x4000, 0),
            (0xb504_f333_f9de_6484, 0x3fff, 0),
            3,
            0x20,
            false,
        ),
        (
            (0xc000_0000_0000_0000, 0x3fff, 0),
            (0x9cc4_70a0_4909_73e8, 0x3fff, 0),
            3,
            0x20,
            false,
        ),
    ] {
        sqrt_case(source, result, precision, pending, rounded_up);
    }
}

#[test]
fn square_root_special_values_keep_signed_zero_and_report_invalid() {
    for (source, result, pending) in [
        ((0_u64, 0x8000, 1), (0_u64, 0x8000, 1), 0),
        (
            (0x8000_0000_0000_0000, 0x7fff, 2),
            (0x8000_0000_0000_0000, 0x7fff, 2),
            0,
        ),
        (
            (0x8000_0000_0000_0000, 0xc000, 0),
            (0xc000_0000_0000_0000, 0xffff, 2),
            1,
        ),
    ] {
        sqrt_case(source, result, 3, pending, false);
    }
}
