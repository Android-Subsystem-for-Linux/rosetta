//! VEX 三操作数、packed 谓词和左输入合并的真机差分。
use super::x64_fixture::Fixture;
use super::x64_simd::{CAPACITY, PC, finish, state};
use super::*;

fn words(bytes: [u8; 16]) -> [u32; 4] {
    core::array::from_fn(|index| {
        u32::from_le_bytes(bytes[index * 4..index * 4 + 4].try_into().unwrap())
    })
}

fn pack_words(words: [u32; 4]) -> [u8; 16] {
    core::array::from_fn(|index| words[index / 4].to_le_bytes()[index % 4])
}

fn check(fixture: &mut Fixture, before: &Frame, bytes: &[u8], result: [u8; 16]) {
    let code = fixture.code(PC, bytes);
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    let mut expected = finish(before, bytes.len());
    expected.q[2] = result;
    expected.q[18] = [0; 16];
    assert_eq!(actual, expected);
}

fn check_fp(fixture: &mut Fixture, before: &Frame, bytes: &[u8], result: [u8; 16]) {
    let code = fixture.code(PC, bytes);
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    let mut expected = finish(before, bytes.len());
    expected.q[2] = result;
    expected.q[18] = [0; 16];
    actual.fpcr &= !0x00c0_0000;
    expected.fpcr &= !0x00c0_0000;
    actual.fpsr &= !0xbf;
    expected.fpsr &= !0xbf;
    assert_eq!(actual, expected);
}

#[test]
fn three_operand_operations_preserve_sources_and_merge_the_left_input() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = state(&fixture);
    before.q[1] = pack_words([1, 2, 3, 4]);
    before.q[2] = pack_words([9, 10, 11, 12]);
    before.q[3] = pack_words([5, 6, 7, 8]);
    before.q[4] = pack_words([0x8000_0000, 0, 0x8000_0000, 0]);

    let mut result = before.q[1];
    result[..4].copy_from_slice(&before.q[3][..4]);
    check(&mut fixture, &before, &[0xc5, 0xf2, 0x10, 0xd3], result);

    result = core::array::from_fn(|index| before.q[1][index].wrapping_add(before.q[3][index]));
    check(&mut fixture, &before, &[0xc5, 0xf1, 0xfc, 0xd3], result);

    result = [0; 16];
    for lane in 0..8 {
        let left = u16::from_le_bytes(before.q[1][lane * 2..lane * 2 + 2].try_into().unwrap());
        result[lane * 2..lane * 2 + 2].copy_from_slice(&(left << 3).to_le_bytes());
    }
    check(&mut fixture, &before, &[0xc5, 0xe9, 0x71, 0xf1, 3], result);

    result = before.q[1];
    result[8..].copy_from_slice(&before.gpr[2].to_le_bytes());
    check(
        &mut fixture,
        &before,
        &[0xc4, 0xe3, 0xf1, 0x22, 0xd2, 1],
        result,
    );

    result = [0; 16];
    for lane in 0..4 {
        let use_right = words(before.q[4])[lane] & 0x8000_0000 != 0;
        let source = if use_right { before.q[3] } else { before.q[1] };
        result[lane * 4..lane * 4 + 4].copy_from_slice(&source[lane * 4..lane * 4 + 4]);
    }
    check(
        &mut fixture,
        &before,
        &[0xc4, 0xe3, 0x71, 0x4a, 0xd3, 0x40],
        result,
    );

    result = [0; 16];
    for (output, (source, lane)) in [(1, 3), (1, 2), (3, 1), (3, 0)].into_iter().enumerate() {
        result[output * 4..output * 4 + 4]
            .copy_from_slice(&before.q[source][lane * 4..lane * 4 + 4]);
    }
    check(
        &mut fixture,
        &before,
        &[0xc5, 0xf0, 0xc6, 0xd3, 0x1b],
        result,
    );

    result = [0; 16];
    result[..8].copy_from_slice(&before.q[1][8..]);
    result[8..].copy_from_slice(&before.q[3][..8]);
    check(&mut fixture, &before, &[0xc5, 0xf1, 0xc6, 0xd3, 1], result);
}

#[test]
fn partial_memory_load_uses_only_eight_bytes_and_preserves_the_left_high_half() {
    let mut fixture = Fixture::new(CAPACITY);
    let data = [0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0xf0];
    fixture.write_bytes(CAPACITY - 8, &data);
    let mut before = state(&fixture);
    before.gpr[3] = CAPACITY as u64 - 8;
    before.q[1] = pack_words([1, 2, 3, 4]);
    before.q[2] = pack_words([5, 6, 7, 8]);
    let mut result = before.q[1];
    result[..8].copy_from_slice(&data);
    check(&mut fixture, &before, &[0xc5, 0xf0, 0x12, 0x13], result);

    let code = fixture.code(PC, &[0xc5, 0xf0, 0x12, 0x13]);
    before.gpr[3] = CAPACITY as u64 - 4;
    let mut actual = before.clone();
    assert!(matches!(
        fixture.execute(&code, &mut actual),
        Stop::Fault(_)
    ));
    assert_eq!(actual, before);
}

#[test]
fn variable_shift_does_not_overwrite_a_count_aliased_with_destination() {
    for count in [0_u64, 2, 255] {
        let mut fixture = Fixture::new(CAPACITY);
        let mut before = state(&fixture);
        before.q[0] = [0; 16];
        before.q[0][..8].copy_from_slice(&count.to_le_bytes());
        before.q[1] = core::array::from_fn(|index| (index as u8).wrapping_mul(17).wrapping_add(3));
        let code = fixture.code(PC, &[0xc5, 0xf1, 0xd1, 0xc0]);
        let mut actual = before.clone();
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough),
            "count={count}"
        );
        let mut expected = finish(&before, 4);
        expected.q[0] = if count > 15 {
            [0; 16]
        } else {
            core::array::from_fn(|index| {
                let lane = index / 2;
                let shift = count as u32;
                let value =
                    u16::from_le_bytes(before.q[1][lane * 2..lane * 2 + 2].try_into().unwrap());
                value.wrapping_shr(shift).to_le_bytes()[index % 2]
            })
        };
        expected.q[16] = [0; 16];
        assert_eq!(actual, expected, "count={count}");
    }
}

#[test]
fn packed_memory_binaries_use_the_actual_right_vector() {
    for (opcode, arithmetic, expected, expected_high) in [
        (0x55_u8, false, 0xc000_0000_0000_0000_u64, 0),
        (0x56, false, 0xfff0_0000_0000_0000, 2.0_f64.to_bits()),
        (0x58, true, (-1.0_f64).to_bits(), 2.0_f64.to_bits()),
    ] {
        let mut fixture = Fixture::new(CAPACITY);
        fixture.write_bytes(0x0f10, &(-2.0_f64).to_bits().to_le_bytes());
        fixture.write_bytes(0x0f18, &0.0_f64.to_bits().to_le_bytes());
        let mut before = state(&fixture);
        before.gpr[5] = 0x8000;
        before.q[0][..8].copy_from_slice(&1.0_f64.to_bits().to_le_bytes());
        before.q[0][8..].copy_from_slice(&2.0_f64.to_bits().to_le_bytes());
        let code = fixture.code(PC, &[0xc5, 0xf9, opcode, 0x85, 0x10, 0x8f, 0xff, 0xff]);
        let mut actual = before.clone();
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough),
            "opcode={opcode:#x}"
        );
        let mut expected_frame = finish(&before, 8);
        expected_frame.q[0][..8].copy_from_slice(&expected.to_le_bytes());
        expected_frame.q[0][8..].copy_from_slice(&expected_high.to_le_bytes());
        expected_frame.q[16] = [0; 16];
        if arithmetic {
            actual.fpcr &= !0x00c0_0000;
            expected_frame.fpcr &= !0x00c0_0000;
            actual.fpsr &= !0xbf;
            expected_frame.fpsr &= !0xbf;
        }
        assert_eq!(actual, expected_frame, "opcode={opcode:#x}");
    }
}

#[test]
fn shuffle_and_struct_return_recompose_the_same_vector() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = state(&fixture);
    before.gpr[5] = 0x6000;
    before.q[0][..8].copy_from_slice(&1.0_f64.to_bits().to_le_bytes());
    before.q[0][8..].copy_from_slice(&2.0_f64.to_bits().to_le_bytes());
    let bytes = [
        0xc5, 0xf9, 0x7f, 0x45, 0xe0, // VMOVDQA [rbp-0x20],xmm0
        0xc5, 0xf9, 0x28, 0x4d, 0xe0, // VMOVAPD xmm1,[rbp-0x20]
        0xc5, 0xf9, 0x28, 0x45, 0xe0, // VMOVAPD xmm0,[rbp-0x20]
        0xc5, 0xf9, 0xc6, 0xc1, 0x01, // VSHUFPD xmm0,xmm0,xmm1,1
        0xc5, 0xf9, 0x29, 0x45, 0xf0, // VMOVAPD [rbp-0x10],xmm0
        0xc5, 0xfa, 0x7e, 0x45, 0xf0, // VMOVQ xmm0,[rbp-0x10]
        0x48, 0x8b, 0x45, 0xf8, // MOV rax,[rbp-0x08]
        0xc4, 0xe3, 0xf9, 0x22, 0xc0, 0x01, // VPINSRQ xmm0,xmm0,rax,1
    ];
    let code = fixture.code(PC, &bytes);
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    let mut expected = finish(&before, bytes.len());
    expected.q[0][..8].copy_from_slice(&2.0_f64.to_bits().to_le_bytes());
    expected.q[0][8..].copy_from_slice(&1.0_f64.to_bits().to_le_bytes());
    expected.q[1][..8].copy_from_slice(&1.0_f64.to_bits().to_le_bytes());
    expected.q[1][8..].copy_from_slice(&2.0_f64.to_bits().to_le_bytes());
    expected.q[16] = [0; 16];
    expected.q[17] = [0; 16];
    expected.gpr[0] = 1.0_f64.to_bits();
    assert_eq!(actual, expected);
}

#[test]
fn scalar_conversion_and_movq_preserve_the_argument_value() {
    let mut fixture = Fixture::new(CAPACITY);
    fixture.write_bytes(CAPACITY - 8, &1.0_f32.to_bits().to_le_bytes());
    let mut before = state(&fixture);
    before.gpr[5] = CAPACITY as u64;
    before.q[3] = pack_words([1, 2, 3, 4]);
    let code = fixture.code(PC, &[0xc5, 0xe2, 0x5a, 0x5d, 0xf8]);
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    let mut expected = finish(&before, 5);
    expected.q[3][..8].copy_from_slice(&1.0_f64.to_bits().to_le_bytes());
    expected.q[19] = [0; 16];
    assert_eq!(actual, expected);

    let code = fixture.code(actual.pc, &[0xc4, 0xe1, 0xf9, 0x7e, 0xd8]);
    let before = actual;
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    let mut expected = finish(&before, 5);
    expected.gpr[0] = u64::from_le_bytes(before.q[3][..8].try_into().unwrap());
    assert_eq!(actual, expected);

    let code = fixture.code(actual.pc, &[0xc4, 0xe1, 0xf9, 0x6e, 0xc0]);
    let before = actual;
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    let mut expected = finish(&before, 5);
    expected.q[0] = [0; 16];
    expected.q[0][..8].copy_from_slice(&before.gpr[0].to_le_bytes());
    expected.q[16] = [0; 16];
    assert_eq!(actual, expected);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Relation {
    Less,
    Equal,
    Greater,
    Unordered,
}

fn predicate(control: u8, relation: Relation) -> bool {
    use Relation::{Equal, Greater, Less, Unordered};
    match control & 0x0f {
        0 => relation == Equal,
        1 => relation == Less,
        2 => matches!(relation, Less | Equal),
        3 => relation == Unordered,
        4 => relation != Equal,
        5 => relation != Less,
        6 => !matches!(relation, Less | Equal),
        7 => relation != Unordered,
        8 => matches!(relation, Equal | Unordered),
        9 => matches!(relation, Less | Unordered),
        10 => relation != Greater,
        11 => false,
        12 => matches!(relation, Less | Greater),
        13 => matches!(relation, Equal | Greater),
        14 => relation == Greater,
        _ => true,
    }
}

#[test]
fn packed_predicates_match_all_32_independent_truth_tables() {
    let left = [0x3f80_0000, 0x3f80_0000, 0x4000_0000, 0x7fc1_2345];
    let right = [0x4000_0000, 0x3f80_0000, 0x3f80_0000, 0x3f80_0000];
    let relations = [
        Relation::Less,
        Relation::Equal,
        Relation::Greater,
        Relation::Unordered,
    ];
    for fast_nan in [false, true] {
        let compile_target = target().with_x64_fast_nan(fast_nan);
        for control in 0..32 {
            let mut fixture = Fixture::new(CAPACITY);
            let mut before = state(&fixture);
            before.q[1] = pack_words(left);
            before.q[3] = pack_words(right);
            let result = pack_words(core::array::from_fn(|lane| {
                if predicate(control, relations[lane]) {
                    u32::MAX
                } else {
                    0
                }
            }));
            let mut expected = finish(&before, 5);
            expected.q[2] = result;
            expected.q[18] = [0; 16];
            if !fast_nan
                && matches!(
                    control,
                    1 | 2 | 5 | 6 | 9 | 10 | 13 | 14 | 16 | 19 | 20 | 23 | 24 | 27 | 28 | 31
                )
            {
                expected.mxcsr |= 1;
            }
            let code = fixture.publish(Fixture::artifact(
                PC,
                &[0xc5, 0xf0, 0xc2, 0xd3, control],
                compile_target,
            ));
            let mut actual = before;
            assert_eq!(
                fixture.execute(&code, &mut actual),
                Stop::Boundary(ExitKind::Fallthrough),
                "fast_nan={fast_nan} control={control}"
            );
            if fast_nan {
                actual.fpsr &= !0xbf;
                expected.fpsr &= !0xbf;
            }
            assert_eq!(actual, expected, "fast_nan={fast_nan} control={control}");
        }
    }
}

#[test]
fn scalar_predicate_keeps_the_left_high_lanes() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = state(&fixture);
    before.q[1] = pack_words([0x3f80_0000, 2, 3, 4]);
    before.q[3] = pack_words([0x3f80_0000, 5, 6, 7]);
    let result = pack_words([u32::MAX, 2, 3, 4]);
    check(&mut fixture, &before, &[0xc5, 0xf2, 0xc2, 0xd3, 0], result);
}

#[test]
fn addsub_and_horizontal_subtract_follow_lane_parity() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = state(&fixture);
    let left = [1.0_f32, 2.0, 3.0, 4.0];
    let right = [0.5_f32, 1.0, 1.5, 2.0];
    before.q[1] = pack_words(left.map(f32::to_bits));
    before.q[3] = pack_words(right.map(f32::to_bits));
    let mut result = pack_words(core::array::from_fn(|lane| {
        if lane % 2 == 0 {
            (left[lane] - right[lane]).to_bits()
        } else {
            (left[lane] + right[lane]).to_bits()
        }
    }));
    check_fp(&mut fixture, &before, &[0xc5, 0xf3, 0xd0, 0xd3], result);

    let left = [4.0_f64, 1.5];
    let right = [3.0_f64, 0.5];
    before.q[1][..8].copy_from_slice(&left[0].to_bits().to_le_bytes());
    before.q[1][8..].copy_from_slice(&left[1].to_bits().to_le_bytes());
    before.q[3][..8].copy_from_slice(&right[0].to_bits().to_le_bytes());
    before.q[3][8..].copy_from_slice(&right[1].to_bits().to_le_bytes());
    result = [0; 16];
    result[..8].copy_from_slice(&(left[0] - left[1]).to_bits().to_le_bytes());
    result[8..].copy_from_slice(&(right[0] - right[1]).to_bits().to_le_bytes());
    check_fp(&mut fixture, &before, &[0xc5, 0xf1, 0x7d, 0xd3], result);

    let qnan = 0x7ff8_0000_0000_0000_u64;
    before.q[1][..8].copy_from_slice(&1.0_f64.to_bits().to_le_bytes());
    before.q[1][8..].copy_from_slice(&2.0_f64.to_bits().to_le_bytes());
    before.q[3][..8].copy_from_slice(&qnan.to_le_bytes());
    before.q[3][8..].copy_from_slice(&(-0.0_f64).to_bits().to_le_bytes());
    result = [0; 16];
    result[..8].copy_from_slice(&qnan.to_le_bytes());
    result[8..].copy_from_slice(&2.0_f64.to_bits().to_le_bytes());
    check_fp(&mut fixture, &before, &[0xc5, 0xf1, 0xd0, 0xd3], result);

    before.q[1][..8].copy_from_slice(&qnan.to_le_bytes());
    before.q[1][8..].copy_from_slice(&1.0_f64.to_bits().to_le_bytes());
    before.q[3][..8].copy_from_slice(&2.0_f64.to_bits().to_le_bytes());
    before.q[3][8..].copy_from_slice(&3.0_f64.to_bits().to_le_bytes());
    result = [0; 16];
    result[..8].copy_from_slice(&qnan.to_le_bytes());
    result[8..].copy_from_slice(&(-1.0_f64).to_bits().to_le_bytes());
    check_fp(&mut fixture, &before, &[0xc5, 0xf1, 0x7d, 0xd3], result);
}
