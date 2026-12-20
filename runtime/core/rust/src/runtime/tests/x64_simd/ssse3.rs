//! SSSE3 的饱和、舍入和最小负数独立边界。
use super::*;

fn words(values: [u16; 8]) -> [u8; 16] {
    core::array::from_fn(|index| values[index / 2].to_le_bytes()[index % 2])
}

fn dwords(values: [u32; 4]) -> [u8; 16] {
    core::array::from_fn(|index| values[index / 4].to_le_bytes()[index % 4])
}

fn bytes(values: [u8; 16]) -> [u8; 16] {
    values
}

fn check(opcode: u16, left: [u8; 16], right: [u8; 16], output: [u8; 16]) {
    let mut fixture = Fixture::new(CAPACITY);
    let encoding = encoding(Some(0x66), opcode, 3, 7, false, false);
    let code = fixture.code(PC, &encoding);
    let mut before = state(&fixture);
    before.q[3] = left;
    before.q[7] = right;
    let mut expected = finish(&before, encoding.len());
    expected.q[3] = output;
    let mut actual = before;
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough),
        "opcode={opcode:#x}"
    );
    assert_eq!(actual, expected, "opcode={opcode:#x}");
}

#[test]
fn horizontal_saturating_add_sub_and_wrapping_subtract_have_distinct_edges() {
    let zero = words([0; 8]);
    check(
        0x3801,
        words([1, 2, 3, 4, 0, 0, 0, 0]),
        words([5, 6, 7, 8, 0, 0, 0, 0]),
        words([3, 7, 0, 0, 11, 15, 0, 0]),
    );
    check(
        0x3802,
        dwords([1, 2, 3, 4]),
        dwords([5, 6, 7, 8]),
        dwords([3, 7, 11, 15]),
    );
    check(
        0x3803,
        words([0x7fff, 0x7fff, 0, 0, 0, 0, 0, 0]),
        zero,
        words([0x7fff, 0, 0, 0, 0, 0, 0, 0]),
    );
    check(
        0x3803,
        words([0x8000, 0x8000, 0, 0, 0, 0, 0, 0]),
        zero,
        words([0x8000, 0, 0, 0, 0, 0, 0, 0]),
    );
    check(
        0x3807,
        words([0x7fff, 0xffff, 0, 0, 0, 0, 0, 0]),
        zero,
        words([0x7fff, 0, 0, 0, 0, 0, 0, 0]),
    );
    check(
        0x3807,
        words([0x8000, 1, 0, 0, 0, 0, 0, 0]),
        zero,
        words([0x8000, 0, 0, 0, 0, 0, 0, 0]),
    );
    check(
        0x3805,
        words([0x7fff, 0xffff, 0, 0, 0, 0, 0, 0]),
        zero,
        words([0x8000, 0, 0, 0, 0, 0, 0, 0]),
    );
}

#[test]
fn rounded_multiply_and_unsigned_signed_pair_add_cover_rounding_and_saturation() {
    let mut minimum = [0x8000_u16; 8];
    check(0x380b, words(minimum), words(minimum), words(minimum));
    minimum[0] = 0x4000;
    check(
        0x380b,
        words(minimum),
        words(minimum),
        words([
            0x2000, 0x8000, 0x8000, 0x8000, 0x8000, 0x8000, 0x8000, 0x8000,
        ]),
    );

    let mut left = [0_u8; 16];
    let mut right = [0_u8; 16];
    left[0] = 255;
    left[1] = 255;
    right[0] = 127;
    right[1] = 127;
    let mut expected = [0_u8; 16];
    expected[0..2].copy_from_slice(&0x7fff_u16.to_le_bytes());
    check(0x3804, left, right, expected);
    right[0] = 128;
    right[1] = 128;
    expected[0..2].copy_from_slice(&0x8000_u16.to_le_bytes());
    check(0x3804, left, right, expected);
    left[0] = 2;
    left[1] = 3;
    right[0] = 4;
    right[1] = 5;
    expected[0..2].copy_from_slice(&23_u16.to_le_bytes());
    check(0x3804, left, right, expected);
}

#[test]
fn sign_and_abs_preserve_minimum_negative_values_and_zero_lanes() {
    let mut left = [0_u8; 16];
    let mut right = [0_u8; 16];
    left[..4].copy_from_slice(&[0x80, 0x80, 5, 5]);
    right[..4].copy_from_slice(&[0xff, 0, 1, 0xff]);
    let mut expected = [0_u8; 16];
    expected[..4].copy_from_slice(&[0x80, 0, 5, 0xfb]);
    check(0x3808, left, right, expected);

    let right = words([0x8000, 0x8001, 0x7fff, 0, 0, 0, 0, 0]);
    let expected = words([0x8000, 0x7fff, 0x7fff, 0, 0, 0, 0, 0]);
    check(0x381d, [0; 16], right, expected);

    let mut right = bytes([0; 16]);
    right[..3].copy_from_slice(&[0x80, 0xff, 0x7f]);
    let mut expected = [0_u8; 16];
    expected[..3].copy_from_slice(&[0x80, 1, 0x7f]);
    check(0x381c, [0; 16], right, expected);
}

#[test]
fn every_byte_control_selects_only_the_low_four_bits_or_zeroes() {
    let mut fixture = Fixture::new(CAPACITY);
    let bytes = encoding(Some(0x66), 0x3800, 3, 7, false, false);
    let code = fixture.code(PC, &bytes);
    let left = core::array::from_fn(|index| index as u8);
    for control in 0..=u8::MAX {
        let right = [control; 16];
        let mut before = state(&fixture);
        before.q[3] = left;
        before.q[7] = right;
        let mut expected = finish(&before, bytes.len());
        expected.q[3] = core::array::from_fn(|_| {
            if control & 0x80 == 0 {
                left[usize::from(control & 0x0f)]
            } else {
                0
            }
        });
        let mut actual = before;
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough),
            "control={control:#04x}"
        );
        assert_eq!(actual, expected, "control={control:#04x}");
    }
}
