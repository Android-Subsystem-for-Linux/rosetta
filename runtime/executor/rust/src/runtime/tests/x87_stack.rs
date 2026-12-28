//! x87 常量、格式转换、TOP/FTW 栈与栈故障的完整现场验证。
use super::x64_fixture::Fixture;
use super::*;
use crate::ir::Width;

const PC: u64 = 0x8000;
pub(super) const SLOT: u64 = 0x5000;
const STACK: u64 = 0x10000;
pub(super) const CAPACITY: usize = 128 * 1024;
const QNAN_LOW: u64 = 0xc000_0000_0000_0000;
const QNAN_HIGH: u64 = 0xffff;

pub(super) fn input(fixture: &Fixture) -> Frame {
    let mut state = fixture.state(PC, STACK);
    state.gpr[3] = SLOT;
    state
}

pub(super) fn after(before: &Frame, length: usize) -> Frame {
    let mut result = before.clone();
    result.pc += length as u64;
    result.exit = ExitKind::Fallthrough.encode(0);
    result
}

fn set_top(frame: &mut Frame, top: u64) {
    frame.x87_status = (frame.x87_status & !0x3800_0000) | (top << 27);
}

pub(super) fn set_slot(frame: &mut Frame, slot: usize, low: u64, high: u64, tag: u64) {
    frame.x87[slot] = [0; 16];
    frame.x87[slot][..8].copy_from_slice(&low.to_le_bytes());
    frame.x87[slot][8..10].copy_from_slice(&(high as u16).to_le_bytes());
    let shift = 32 + slot * 2;
    frame.x87_status = (frame.x87_status & !(3_u64 << shift)) | (tag << shift);
}

pub(super) fn push(frame: &mut Frame, low: u64, high: u64, tag: u64) {
    let top = ((frame.x87_status >> 27) & 7).wrapping_sub(1) & 7;
    set_top(frame, top);
    set_slot(frame, top as usize, low, high, tag);
}

pub(super) fn pop(frame: &mut Frame) {
    let top = (frame.x87_status >> 27) & 7;
    let shift = 32 + top as usize * 2;
    frame.x87_status = (frame.x87_status & !(3_u64 << shift)) | (3_u64 << shift);
    set_top(frame, (top + 1) & 7);
}

pub(super) fn execute(fixture: &mut Fixture, bytes: &[u8], before: &Frame) -> Frame {
    let code = fixture.code(PC, bytes);
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough),
        "bytes={bytes:02x?}"
    );
    actual
}

#[test]
fn constants_and_stack_load_have_exact_80_bit_values_and_tags() {
    for (bytes, low, high, tag) in [
        (&[0xd9, 0xe8][..], 0x8000_0000_0000_0000, 0x3fff, 0),
        (&[0xd9, 0xe9][..], 0xd49a_784b_cd1b_8afe, 0x4000, 0),
        (&[0xd9, 0xea][..], 0xb8aa_3b29_5c17_f0bc, 0x3fff, 0),
        (&[0xd9, 0xeb][..], 0xc90f_daa2_2168_c235, 0x4000, 0),
        (&[0xd9, 0xec][..], 0x9a20_9a84_fbcf_f798, 0x3ffd, 0),
        (&[0xd9, 0xed][..], 0xb172_17f7_d1cf_79ac, 0x3ffe, 0),
        (&[0xd9, 0xee][..], 0, 0, 1),
    ] {
        let mut fixture = Fixture::new(CAPACITY);
        let before = input(&fixture);
        let actual = execute(&mut fixture, bytes, &before);
        let mut expected = after(&before, bytes.len());
        push(&mut expected, low, high, tag);
        assert_eq!(actual, expected, "bytes={bytes:02x?}");
    }

    let mut fixture = Fixture::new(CAPACITY);
    let mut before = input(&fixture);
    before.x87_status |= 0xffff_u64 << 32;
    set_top(&mut before, 3);
    set_slot(&mut before, 5, 0xc90f_daa2_2168_c235, 0x4000, 0);
    let actual = execute(&mut fixture, &[0xd9, 0xc2], &before);
    let mut expected = after(&before, 2);
    push(&mut expected, 0xc90f_daa2_2168_c235, 0x4000, 0);
    assert_eq!(actual, expected);
}

#[test]
fn narrow_loads_cover_normals_subnormals_infinities_and_nans() {
    for (single, raw, low, high, tag, pending) in [
        (true, 0x3fc0_0000, 0xc000_0000_0000_0000, 0x3fff, 0, 0),
        (true, 1, 0x8000_0000_0000_0000, 0x3f6a, 0, 2),
        (true, 0x7f80_0000, 0x8000_0000_0000_0000, 0x7fff, 2, 0),
        (
            true,
            0x7f81_2345,
            ((0x0080_0000 | 0x0001_2345_u64) << 40) | (1 << 62),
            0x7fff,
            2,
            1,
        ),
        (
            false,
            0x3ff8_0000_0000_0000,
            0xc000_0000_0000_0000,
            0x3fff,
            0,
            0,
        ),
        (false, 1, 0x8000_0000_0000_0000, 0x3bcd, 0, 2),
        (
            false,
            0x7ff8_1234_5678_9abc,
            (0x0018_1234_5678_9abc_u64) << 11,
            0x7fff,
            2,
            0,
        ),
    ] {
        let raw: u64 = raw;
        let mut fixture = Fixture::new(CAPACITY);
        fixture.write_bytes(SLOT as usize, &raw.to_le_bytes());
        let before = input(&fixture);
        let bytes = if single {
            &[0xd9, 0x03][..]
        } else {
            &[0xdd, 0x03][..]
        };
        let actual = execute(&mut fixture, bytes, &before);
        let mut expected = after(&before, 2);
        expected.x87_status |= pending << 16;
        push(&mut expected, low, high, tag);
        assert_eq!(actual, expected, "raw={raw:#x}");
    }
}

#[test]
fn register_and_extended_stores_commit_before_pop() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = input(&fixture);
    before.x87_status &= !(0xffff_u64 << 32);
    set_top(&mut before, 2);
    set_slot(&mut before, 2, 0xc90f_daa2_2168_c235, 0x4000, 0);
    set_slot(&mut before, 5, 0x1111_2222_3333_4444, 0x1234, 1);

    let actual = execute(&mut fixture, &[0xdd, 0xd3], &before);
    let mut expected = after(&before, 2);
    set_slot(&mut expected, 5, 0xc90f_daa2_2168_c235, 0x4000, 0);
    assert_eq!(actual, expected);

    let actual = execute(&mut fixture, &[0xdd, 0xdb], &before);
    let mut expected = after(&before, 2);
    set_slot(&mut expected, 5, 0xc90f_daa2_2168_c235, 0x4000, 0);
    pop(&mut expected);
    assert_eq!(actual, expected);

    let actual = execute(&mut fixture, &[0xdb, 0x3b], &before);
    let mut expected = after(&before, 2);
    pop(&mut expected);
    assert_eq!(actual, expected);
    let memory = fixture.bytes();
    assert_eq!(
        &memory[SLOT as usize..SLOT as usize + 8],
        &0xc90f_daa2_2168_c235_u64.to_le_bytes()
    );
    assert_eq!(
        &memory[SLOT as usize + 8..SLOT as usize + 10],
        &0x4000_u16.to_le_bytes()
    );
}

#[test]
fn extended_load_status_and_roundtrip_preserve_payloads() {
    for (low, high, tag, pending, stored_low) in [
        (0xc90f_daa2_2168_c235, 0x4000, 0, 0, 0xc90f_daa2_2168_c235),
        (0, 0x8000, 1, 0, 0),
        (0x8000_0000_0000_0000, 0x7fff, 2, 0, 0x8000_0000_0000_0000),
        (1, 0, 2, 2, 1),
        (0x8000_0000_0000_0001, 0x7fff, 2, 1, 0xc000_0000_0000_0001),
    ] {
        let low: u64 = low;
        let mut fixture = Fixture::new(CAPACITY);
        fixture.write_bytes(SLOT as usize, &low.to_le_bytes());
        fixture.write_bytes(SLOT as usize + 8, &(high as u16).to_le_bytes());
        let before = input(&fixture);
        let actual = execute(&mut fixture, &[0xdb, 0x2b], &before);
        let mut expected = after(&before, 2);
        expected.x87_status |= pending << 16;
        push(&mut expected, stored_low, high, tag);
        assert_eq!(actual, expected, "low={low:#x} high={high:#x}");
    }
}

#[test]
fn stack_faults_set_sf_c1_ie_and_masked_or_unmasked_commit_correctly() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = input(&fixture);
    before.x87_status &= !(0xffff_u64 << 32);
    let actual = execute(&mut fixture, &[0xd9, 0xe8], &before);
    let mut expected = after(&before, 2);
    expected.x87_status |= (1 << 16) | (1 << 22) | (1 << 25);
    push(&mut expected, QNAN_LOW, QNAN_HIGH, 2);
    assert_eq!(actual, expected);

    let mut unmasked = before.clone();
    unmasked.x87_status &= !1;
    let code = fixture.code(PC, &[0xd9, 0xe8]);
    let mut actual = unmasked.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("unmasked stack overflow did not fault")
    };
    assert_eq!(fault.signal(), libc::SIGFPE);
    let mut expected = unmasked;
    expected.x87_status |= (1 << 16) | (1 << 22) | (1 << 25);
    expected.exit = ExitKind::X64InvalidOperation.encode(2);
    assert_eq!(actual, expected);

    let mut before = input(&fixture);
    before.x87_status &= !0x3800_0000;
    let actual = execute(&mut fixture, &[0xdb, 0x3b], &before);
    let mut expected = after(&before, 2);
    expected.x87_status |= (1 << 16) | (1 << 22);
    expected.x87_status &= !(1 << 25);
    pop(&mut expected);
    assert_eq!(actual, expected);
    let memory = fixture.bytes();
    assert_eq!(
        &memory[SLOT as usize..SLOT as usize + 8],
        &QNAN_LOW.to_le_bytes()
    );
    assert_eq!(
        &memory[SLOT as usize + 8..SLOT as usize + 10],
        &0xffff_u16.to_le_bytes()
    );

    let mut unmasked = before.clone();
    unmasked.x87_status &= !1;
    fixture.write_bytes(SLOT as usize, &[0xcc; 16]);
    let code = fixture.code(PC, &[0xdb, 0x3b]);
    let mut actual = unmasked.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("unmasked stack underflow did not fault")
    };
    assert_eq!(fault.signal(), libc::SIGFPE);
    let mut expected = unmasked;
    expected.x87_status |= (1 << 16) | (1 << 22);
    expected.x87_status &= !(1 << 25);
    expected.exit = ExitKind::X64InvalidOperation.encode(2);
    assert_eq!(actual, expected);
    assert_eq!(
        &fixture.bytes()[SLOT as usize..SLOT as usize + 16],
        &[0xcc; 16]
    );
}

fn integer_model(low: u64, high: u64, width: Width, rounding: u64) -> (u64, u64) {
    let exponent = high & 0x7fff;
    let negative = high & 0x8000 != 0;
    let indefinite = 1_u64 << (width.bits() - 1);
    if exponent == 0x7fff {
        return (indefinite, 1);
    }
    if exponent == 0 && low == 0 {
        return (0, 0);
    }
    let exponent = if exponent == 0 { 1 } else { exponent };
    let exponent = exponent as i64 - 16383;
    if exponent > 63 {
        return (indefinite, 1);
    }
    let (mut quotient, inexact, remainder) = if exponent < 0 {
        (0_u128, true, None)
    } else if exponent == 63 {
        (u128::from(low), false, Some((0, 0)))
    } else {
        let shift = (63 - exponent) as u32;
        let quotient = u128::from(low) >> shift;
        let remainder = u128::from(low) & ((1_u128 << shift) - 1);
        (
            quotient,
            remainder != 0,
            Some((remainder, 1_u128 << (shift - 1))),
        )
    };
    let increment = inexact
        && match rounding {
            0 => {
                if exponent < 0 {
                    exponent == -1 && low > 1_u64 << 63
                } else {
                    let (remainder, halfway) = remainder.unwrap();
                    remainder > halfway || remainder == halfway && quotient & 1 != 0
                }
            }
            1 => negative,
            2 => !negative,
            3 => false,
            _ => unreachable!("x87 rounding mode"),
        };
    if increment {
        quotient += 1;
    }
    let positive_limit = (1_u128 << (width.bits() - 1)) - 1;
    let negative_limit = 1_u128 << (width.bits() - 1);
    if (!negative && quotient > positive_limit) || (negative && quotient > negative_limit) {
        return (indefinite, 1);
    }
    let signed = if negative {
        -(quotient as i128)
    } else {
        quotient as i128
    };
    let mask = if width == Width::Double {
        u64::MAX
    } else {
        (1_u64 << width.bits()) - 1
    };
    (signed as u64 & mask, if inexact { 0x20 } else { 0 })
}

fn truncate_model(low: u64, high: u64, width: Width) -> (u64, u64) {
    integer_model(low, high, width, 3)
}

#[test]
fn truncating_integer_stores_cover_boundaries_signs_and_exceptions() {
    let cases: [(u64, u64); 12] = [
        (0xc000_0000_0000_0000, 0x3fff),
        (0xc000_0000_0000_0000, 0xbfff),
        (0x8000_0000_0000_0000, 0x3ffe),
        (0x8000_0000_0000_0000, 0xbffe),
        (0x8000_0000_0000_0000, 0x4000),
        (0xffff_8000_0000_0000, 0x400d),
        (0x8000_0000_0000_0000, 0x400e),
        (0x8000_0000_0000_0000, 0x4040),
        (0x8000_0000_0000_0000, 0x7fff),
        (0xc000_0000_0000_0001, 0x7fff),
        (1, 0),
        (0, 0x8000),
    ];
    for width in [Width::Half, Width::Word, Width::Double] {
        let bytes = match width {
            Width::Half => &[0xdf, 0x0b][..],
            Width::Word => &[0xdb, 0x0b][..],
            Width::Double => &[0xdd, 0x0b][..],
            _ => unreachable!("FISTTP width"),
        };
        for (low, high) in cases {
            let mut fixture = Fixture::new(CAPACITY);
            let mut before = input(&fixture);
            let tag = if high & 0x7fff == 0 {
                if low == 0 { 1 } else { 2 }
            } else if high & 0x7fff == 0x7fff {
                2
            } else {
                0
            };
            set_slot(&mut before, 0, low, high, tag);
            let actual = execute(&mut fixture, bytes, &before);
            let (result, pending) = truncate_model(low, high, width);
            let mut expected = after(&before, 2);
            expected.x87_status |= pending << 16;
            pop(&mut expected);
            assert_eq!(
                actual, expected,
                "width={width:?} low={low:#x} high={high:#x}"
            );
            let size = usize::from(width.bits() / 8);
            assert_eq!(
                &fixture.bytes()[SLOT as usize..SLOT as usize + size],
                &result.to_le_bytes()[..size],
                "width={width:?} low={low:#x} high={high:#x}"
            );
        }
    }
}

#[test]
fn rounded_integer_stores_cover_all_control_word_modes_and_rounded_overflow() {
    let cases: [(u64, u64); 14] = [
        (0xc000_0000_0000_0000, 0x3fff),
        (0xc000_0000_0000_0000, 0xbfff),
        (0xd000_0000_0000_0000, 0x4000),
        (0xe000_0000_0000_0000, 0x4000),
        (0xd000_0000_0000_0000, 0xc000),
        (0x8000_0000_0000_0000, 0x3ffe),
        (0x8000_0000_0000_0000, 0xbffe),
        (0xc000_0000_0000_0000, 0x3ffe),
        (0x8000_0000_0000_0000, 0x3ffd),
        (0xc000_0000_0000_0000, 0xbffe),
        (0xffff_c000_0000_0000, 0x400d),
        (0xffff_c000_0000_0000, 0xc00d),
        (0x8000_0000_0000_0000, 0x4040),
        (1, 0),
    ];
    for width in [Width::Half, Width::Word, Width::Double] {
        let bytes = match width {
            Width::Half => &[0xdf, 0x1b][..],
            Width::Word => &[0xdb, 0x1b][..],
            Width::Double => &[0xdf, 0x3b][..],
            _ => unreachable!("FISTP width"),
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
                let (result, pending) = integer_model(low, high, width, rounding);
                let mut expected = after(&before, 2);
                expected.x87_status |= pending << 16;
                pop(&mut expected);
                assert_eq!(actual, expected, "width={width:?} rounding={rounding}");
                let size = usize::from(width.bits() / 8);
                assert_eq!(
                    &fixture.bytes()[SLOT as usize..SLOT as usize + size],
                    &result.to_le_bytes()[..size],
                    "width={width:?} rounding={rounding} low={low:#x} high={high:#x}"
                );
            }
        }
    }
}

#[test]
fn empty_integer_store_has_the_same_stack_fault_contract() {
    let mut fixture = Fixture::new(CAPACITY);
    let before = input(&fixture);
    let actual = execute(&mut fixture, &[0xdb, 0x0b], &before);
    let mut expected = after(&before, 2);
    expected.x87_status |= (1 << 16) | (1 << 22);
    expected.x87_status &= !(1 << 25);
    pop(&mut expected);
    assert_eq!(actual, expected);
    assert_eq!(fixture.read(SLOT) as u32, 0x8000_0000);

    let mut unmasked = before.clone();
    unmasked.x87_status &= !1;
    fixture.write_bytes(SLOT as usize, &[0xcc; 8]);
    let code = fixture.code(PC, &[0xdb, 0x0b]);
    let mut actual = unmasked.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("unmasked empty FISTTP did not fault")
    };
    assert_eq!(fault.signal(), libc::SIGFPE);
    let mut expected = unmasked;
    expected.x87_status |= (1 << 16) | (1 << 22);
    expected.x87_status &= !(1 << 25);
    expected.exit = ExitKind::X64InvalidOperation.encode(2);
    assert_eq!(actual, expected);
    assert_eq!(
        &fixture.bytes()[SLOT as usize..SLOT as usize + 8],
        &[0xcc; 8]
    );
}

#[test]
fn exchange_swaps_values_and_tags_before_the_completion_point() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = input(&fixture);
    set_slot(&mut before, 0, 0x8000_0000_0000_0000, 0x3fff, 0);
    set_slot(&mut before, 1, 0xc90f_daa2_2168_c235, 0x4000, 0);
    let actual = execute(&mut fixture, &[0xd9, 0xc9], &before);
    let mut expected = after(&before, 2);
    set_slot(&mut expected, 0, 0xc90f_daa2_2168_c235, 0x4000, 0);
    set_slot(&mut expected, 1, 0x8000_0000_0000_0000, 0x3fff, 0);
    assert_eq!(actual, expected);
}

#[test]
fn sign_operations_preserve_payloads_and_empty_stack_behavior() {
    for (bytes, high, expected_high) in [
        (&[0xd9, 0xe0][..], 0x3fff, 0xbfff),
        (&[0xd9, 0xe0][..], 0xbfff, 0x3fff),
        (&[0xd9, 0xe1][..], 0xbfff, 0x3fff),
    ] {
        let mut fixture = Fixture::new(CAPACITY);
        let mut before = input(&fixture);
        set_slot(&mut before, 0, 0xc000_0000_0000_0000, high, 0);
        let actual = execute(&mut fixture, bytes, &before);
        let mut expected = after(&before, 2);
        set_slot(&mut expected, 0, 0xc000_0000_0000_0000, expected_high, 0);
        assert_eq!(actual, expected);
    }

    for (bytes, expected_high) in [(&[0xd9, 0xe0][..], 0x7fff), (&[0xd9, 0xe1][..], 0x7fff)] {
        let mut fixture = Fixture::new(CAPACITY);
        let before = input(&fixture);
        let actual = execute(&mut fixture, bytes, &before);
        let mut expected = after(&before, 2);
        expected.x87_status |= (1 << 16) | (1 << 22);
        expected.x87_status &= !(1 << 25);
        set_slot(&mut expected, 0, QNAN_LOW, expected_high, 2);
        assert_eq!(actual, expected);
    }
}

#[test]
fn memory_store_faults_preserve_x87_stack_and_status_for_retry() {
    use super::x64_fixture::guard::FaultCase;
    // Guardrail 1: FSTP m64 / FISTP m64 must fault in Arena BEFORE popping ST0 or committing status.
    for (name, bytes, expected_bytes) in [
        (
            "fstp-m64",
            &[0xdd, 0x1b][..],
            1.5_f64.to_bits().to_le_bytes(),
        ),
        ("fistp-m64", &[0xdf, 0x3b][..], 2_i64.to_le_bytes()),
    ] {
        let mut fixture = Fixture::new(CAPACITY);
        let code = fixture.code(PC, bytes);
        let page_size = fixture.memory.page_size();
        fixture.assert_memory_fault_and_retry(
            &code,
            FaultCase::write(SLOT as usize, SLOT as usize & !(page_size - 1), 8, name),
            |fixture| {
                let mut before = input(fixture);
                set_slot(&mut before, 0, 0xc000_0000_0000_0000, 0x3fff, 0);
                (before, fixture.bytes())
            },
            |fixture, before| {
                let mut expected = after(before, bytes.len());
                if name == "fistp-m64" {
                    expected.x87_status |= 0x20 << 16;
                }
                pop(&mut expected);
                let mut memory = fixture.bytes();
                memory[SLOT as usize..SLOT as usize + 8].copy_from_slice(&expected_bytes);
                (expected, memory)
            },
        );
    }
}
