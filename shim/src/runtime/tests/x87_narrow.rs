//! 80 位到 32/64 位浮点存储的独立位模型与完整现场验证。
use super::x64_fixture::Fixture;
use super::x87_stack::{CAPACITY, SLOT, after, execute, input, pop, set_slot};
use crate::ir::X87Width;

fn rounded(mut quotient: u128, remainder: u128, shift: u32, rounding: u64, negative: bool) -> u128 {
    let inexact = remainder != 0;
    let increment = match rounding {
        0 => {
            if shift > 64 {
                false
            } else {
                let halfway = if shift == 64 {
                    1_u128 << 63
                } else {
                    1_u128 << (shift - 1)
                };
                remainder > halfway || remainder == halfway && quotient & 1 != 0
            }
        }
        1 => negative && inexact,
        2 => !negative && inexact,
        3 => false,
        _ => unreachable!("x87 rounding"),
    };
    if increment {
        quotient += 1;
    }
    quotient
}

fn narrow_model(low: u64, high: u64, width: X87Width, rounding: u64) -> (u64, u64) {
    let single = width == X87Width::Single;
    let (precision, minimum, maximum, bias) = if single {
        (24_u32, -126_i64, 127_i64, 127_i64)
    } else {
        (53_u32, -1022_i64, 1023_i64, 1023_i64)
    };
    let negative = high & 0x8000 != 0;
    let sign = if negative {
        1_u64 << if single { 31 } else { 63 }
    } else {
        0
    };
    let exponent = high & 0x7fff;
    let infinity = sign | (((maximum + bias + 1) as u64) << (precision - 1));
    if exponent == 0x7fff {
        if low == 1_u64 << 63 {
            return (infinity, 0);
        }
        let shift = 64 - precision;
        let mask = (1_u128 << (precision - 1)) - 1;
        let mut fraction = u128::from(low) >> shift & mask;
        if fraction == 0 {
            fraction = 1;
        }
        let mut pending = 0;
        if low & (1_u64 << 62) == 0 {
            pending = 1;
            fraction |= 1_u128 << (precision - 2);
        }
        return (infinity | fraction as u64, pending);
    }
    if exponent == 0 && low == 0 {
        return (sign, 0);
    }
    let exponent = if exponent == 0 { 1 } else { exponent };
    let mut exponent = exponent as i64 - 16383;
    if exponent > maximum {
        return narrow_overflow(sign, rounding, negative, precision, maximum, bias);
    }
    if exponent >= minimum {
        let shift = 64 - precision;
        let mask = (1_u128 << shift) - 1;
        let mut quotient = u128::from(low) >> shift;
        let remainder = u128::from(low) & mask;
        quotient = rounded(quotient, remainder, shift, rounding, negative);
        if quotient == 1_u128 << precision {
            quotient >>= 1;
            exponent += 1;
        }
        if exponent > maximum {
            return narrow_overflow(sign, rounding, negative, precision, maximum, bias);
        }
        let raw = sign
            | ((exponent + bias) as u64) << (precision - 1)
            | (quotient & ((1_u128 << (precision - 1)) - 1)) as u64;
        return (raw, if remainder == 0 { 0 } else { 0x20 });
    }
    let shift = 64 + minimum - i64::from(precision) - exponent;
    let (mut quotient, remainder) = if shift >= 64 {
        (0, u128::from(low))
    } else {
        (
            u128::from(low) >> shift,
            u128::from(low) & ((1_u128 << shift) - 1),
        )
    };
    quotient = rounded(quotient, remainder, shift as u32, rounding, negative);
    let minimum_normal = 1_u128 << (precision - 1);
    let pending = if remainder == 0 { 0 } else { 0x20 };
    if quotient == minimum_normal {
        (sign | minimum_normal as u64, pending)
    } else {
        (
            sign | quotient as u64,
            pending | if remainder == 0 { 0 } else { 0x10 },
        )
    }
}

fn narrow_overflow(
    sign: u64,
    rounding: u64,
    negative: bool,
    precision: u32,
    maximum: i64,
    bias: i64,
) -> (u64, u64) {
    let infinity = sign | (((maximum + bias + 1) as u64) << (precision - 1));
    let to_infinity = rounding == 0 || rounding == 1 && negative || rounding == 2 && !negative;
    if to_infinity {
        (infinity, 0x28)
    } else {
        (
            sign | (((maximum + bias) as u64) << (precision - 1))
                | ((1_u64 << (precision - 1)) - 1),
            0x28,
        )
    }
}

#[test]
fn narrow_stores_cover_all_rounding_modes_boundaries_and_special_values() {
    let cases: [(u64, u64); 14] = [
        (0xc000_0000_0000_0000, 0x3fff),
        (0xc000_0000_0000_0000, 0xbfff),
        (0x8000_0080_0000_0000, 0x3fff),
        (0x8000_00c0_0000_0000, 0x3fff),
        (0x8000_0000_0000_0000, 0x3f81),
        (0xffff_ffff_ffff_ffff, 0x3f80),
        (0x8000_0000_0000_0000, 0x3f7d),
        (0x8000_0000_0000_0000, 0x3f69),
        (0xffff_ff00_0000_0000, 0x407f),
        (0xffff_ff80_0000_0000, 0x407f),
        (0x8000_0000_0000_0000, 0x7fff),
        (0xc000_0000_0000_0001, 0x7fff),
        (0x8000_0000_0000_0001, 0x7fff),
        (0, 0x8000),
    ];
    for width in [X87Width::Single, X87Width::Double] {
        let bytes = if width == X87Width::Single {
            &[0xd9, 0x1b][..]
        } else {
            &[0xdd, 0x1b][..]
        };
        for rounding in 0..4 {
            for (low, high) in cases {
                let mut fixture = Fixture::new(CAPACITY);
                let mut before = input(&fixture);
                before.x87_status = (before.x87_status & !(3_u64 << 10)) | (rounding << 10);
                let tag = if high & 0x7fff == 0 {
                    if low == 0 { 1 } else { 2 }
                } else if high & 0x7fff == 0x7fff {
                    2
                } else {
                    0
                };
                set_slot(&mut before, 0, low, high, tag);
                let actual = execute(&mut fixture, bytes, &before);
                let (raw, pending) = narrow_model(low, high, width, rounding);
                let mut expected = after(&before, 2);
                expected.x87_status |= pending << 16;
                pop(&mut expected);
                assert_eq!(actual, expected, "width={width:?} rounding={rounding}");
                let size = if width == X87Width::Single { 4 } else { 8 };
                assert_eq!(
                    &fixture.bytes()[SLOT as usize..SLOT as usize + size],
                    &raw.to_le_bytes()[..size],
                    "width={width:?} rounding={rounding} low={low:#x} high={high:#x}"
                );
            }
        }
    }
}

#[test]
fn narrow_store_without_pop_keeps_top() {
    let low = 0xc000_0000_0000_0000;
    let high = 0x3fff;
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = input(&fixture);
    set_slot(&mut before, 0, low, high, 0);
    let actual = execute(&mut fixture, &[0xd9, 0x13], &before);
    let (raw, pending) = narrow_model(low, high, X87Width::Single, 0);
    let mut expected = after(&before, 2);
    expected.x87_status |= pending << 16;
    assert_eq!(actual, expected);
    assert_eq!(fixture.read(SLOT) as u32, raw as u32);
}
