//! FILD 的符号扩展、INT_MIN 与精确 80 位结果。
use super::x64_fixture::Fixture;
use super::x87_stack::{CAPACITY, SLOT, after, execute, input, push};
use crate::ir::Width;

fn extended(raw: u64, width: Width) -> (u64, u64, u64) {
    let signed = match width {
        Width::Half => i64::from(raw as u16 as i16),
        Width::Word => i64::from(raw as u32 as i32),
        Width::Double => raw as i64,
        _ => unreachable!("FILD width"),
    };
    if signed == 0 {
        return (0, 0, 1);
    }
    let magnitude = signed.unsigned_abs();
    let highest = 63 - magnitude.leading_zeros();
    let low = magnitude << (63 - highest);
    let high = u64::from(highest) + 16383 + if signed < 0 { 0x8000 } else { 0 };
    (low, high, 0)
}

#[test]
fn integer_loads_are_exact_for_all_widths_and_sign_boundaries() {
    for (bytes, width, values) in [
        (
            &[0xdf, 0x03][..],
            Width::Half,
            [0, 1, 0xffff, 0x7fff, 0x8000, 0x1234, 0x8001],
        ),
        (
            &[0xdb, 0x03][..],
            Width::Word,
            [
                0,
                1,
                0xffff_ffff,
                0x7fff_ffff,
                0x8000_0000,
                0x1234_5678,
                0x8000_0001,
            ],
        ),
        (
            &[0xdf, 0x2b][..],
            Width::Double,
            [
                0,
                1,
                0xffff_ffff_ffff_ffff,
                0x7fff_ffff_ffff_ffff,
                0x8000_0000_0000_0000,
                0x0123_4567_89ab_cdef,
                0x8000_0000_0000_0001,
            ],
        ),
    ] {
        for raw in values {
            let raw: u64 = raw;
            let mut fixture = Fixture::new(CAPACITY);
            fixture.write_bytes(SLOT as usize, &raw.to_le_bytes());
            let before = input(&fixture);
            let actual = execute(&mut fixture, bytes, &before);
            let (low, high, tag) = extended(raw, width);
            let mut expected = after(&before, 2);
            push(&mut expected, low, high, tag);
            assert_eq!(actual, expected, "width={width:?} raw={raw:#x}");
        }
    }
}
