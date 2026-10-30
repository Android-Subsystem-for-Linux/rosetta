//! SSE4.2 字符串矩阵的索引、掩码和独立标志验证。
use super::x64_fixture::Fixture;
use super::x64_simd::{CAPACITY, PC, finish, state};
use super::*;

fn execute(fixture: &mut Fixture, bytes: &[u8], before: &Frame) -> Frame {
    let code = fixture.code(PC, bytes);
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    actual
}

fn after(before: &Frame, length: usize, cf: bool, zf: bool, sf: bool, of: bool) -> Frame {
    let mut result = finish(before, length);
    result.flags = (before.flags & !0x8d5)
        | u64::from(cf)
        | (u64::from(zf) << 6)
        | (u64::from(sf) << 7)
        | (u64::from(of) << 11);
    result.deferred = [0; 4];
    result
}

fn strings() -> ([u8; 16], [u8; 16]) {
    (*b"This is a string", *b"is\0             ")
}

#[test]
fn implicit_equal_any_produces_index_mask_and_flags() {
    let (a, b) = strings();
    for opcode in [0x63, 0x62] {
        let mut fixture = Fixture::new(CAPACITY);
        let mut before = state(&fixture);
        before.q[0] = a;
        before.q[1] = b;
        let bytes = &[0x66, 0x0f, 0x3a, opcode, 0xc1, 0x00][..];
        let actual = execute(&mut fixture, bytes, &before);
        let mut expected = after(&before, bytes.len(), true, true, false, true);
        if opcode == 0x63 {
            expected.gpr[1] = 0;
        } else {
            expected.q[0] = [3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        }
        assert_eq!(actual, expected, "opcode={opcode:#x}");
    }
}

#[test]
fn explicit_range_checks_both_bounds_and_complete_word_lanes() {
    let a = *b"This is a string";
    let b = *b"This\0 string    ";
    for (control, count, mask) in [(0x04_u8, 16_u64, 0xffef_u16), (0x05, 8, 0x006f)] {
        let mut fixture = Fixture::new(CAPACITY);
        let mut before = state(&fixture);
        let (left, right) = if control & 1 == 0 {
            (a, b)
        } else {
            let widen = |input: [u8; 16]| {
                core::array::from_fn(|index| if index % 2 == 0 { input[index / 2] } else { 0 })
            };
            (widen(a), widen(b))
        };
        before.q[0] = left;
        before.q[1] = right;
        before.gpr[0] = count;
        before.gpr[2] = count;
        let bytes = &[0x66, 0x0f, 0x3a, 0x60, 0xc1, control][..];
        let actual = execute(&mut fixture, bytes, &before);
        let mut expected = after(&before, bytes.len(), true, false, false, true);
        expected.q[0] = [0; 16];
        expected.q[0][..2].copy_from_slice(&mask.to_le_bytes());
        assert_eq!(actual, expected, "control={control:#x}");
    }
}

#[test]
fn explicit_equal_ordered_finds_substring_without_inventing_of() {
    let (a, b) = strings();
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = state(&fixture);
    before.q[0] = a;
    before.q[1] = b;
    before.gpr[0] = 16;
    before.gpr[2] = 2;
    let bytes = &[0x66, 0x0f, 0x3a, 0x61, 0xc1, 0x0c][..];
    let actual = execute(&mut fixture, bytes, &before);
    let mut expected = after(&before, bytes.len(), false, true, false, false);
    expected.gpr[1] = 16;
    assert_eq!(actual, expected);
}
