//! SSE4.2 字符串矩阵的索引、掩码和独立标志验证。
use super::x64_fixture::Fixture;
use super::x64_simd::{CAPACITY, PC, SLOT, finish, state};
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

#[test]
fn unaligned_legacy_sse42_memory_operands_execute_without_gp() {
    let mut fixture = Fixture::new(CAPACITY);
    let unaligned = SLOT + 0x0e;
    fixture.write_bytes(unaligned as usize, b"GET / HTTP/1.1\r\n");

    // 精确复现 node:26-slim llhttp 指令：`66 41 0f 3a 61 06 14` = `pcmpestri xmm0, [r14], 0x14`
    // （imm8=0x14：无符号字节 Ranges + 负极性，找出首个不在 `0x20..=0x7e` 范围内的 `\r` 下标 14）。
    let mut before = state(&fixture);
    before.q[0] = *b" ~              ";
    before.gpr[0] = 2; // eax = 1 range pair [0x20, 0x7e]
    before.gpr[2] = 16; // edx = len([r14])
    before.gpr[14] = unaligned;
    let pcmpestri = &[0x66, 0x41, 0x0f, 0x3a, 0x61, 0x06, 0x14][..];
    let actual = execute(&mut fixture, pcmpestri, &before);
    assert_eq!(actual.pc, PC + pcmpestri.len() as u64);
    assert_eq!(
        actual.gpr[1], 14,
        "first CR (0x0d outside 0x20..=0x7e) at index 14"
    );

    // legacy SSE PCMPISTRI xmm0, [r14], 0x00 (unaligned offset SLOT + 1)
    let odd = SLOT + 1;
    fixture.write_bytes(odd as usize, b"hello world\0    ");
    let mut before = state(&fixture);
    before.q[0] = *b"w\0              ";
    before.gpr[14] = odd;
    let pcmpistri = &[0x66, 0x41, 0x0f, 0x3a, 0x63, 0x06, 0x00][..];
    let actual = execute(&mut fixture, pcmpistri, &before);
    assert_eq!(actual.pc, PC + pcmpistri.len() as u64);
    assert_eq!(actual.gpr[1], 6, "'w' in 'hello world' at index 6");
}
