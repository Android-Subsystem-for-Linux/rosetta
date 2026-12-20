//! 256 位 YMM 的双半部、合并结果与精确状态提交。
use super::x64_fixture::boundary::{BoundaryOptions, BoundarySnapshot, TrapConfig};
use super::x64_fixture::{Fixture, native_fp as native};
use super::x64_simd::{CAPACITY, PC, finish, state};
use super::*;

fn same_native(actual: &Frame, expected: &Frame) -> bool {
    native(actual.clone()) == native(expected.clone())
}

mod blend;
mod duplicate;
mod mask_memory;
mod non_temporal;
mod packed_convert;
mod packed_integer;
mod permutation;
mod shift;
mod variable;

fn execute(fixture: &mut Fixture, before: &Frame, bytes: &[u8], expected: &Frame) {
    let code = fixture.code(PC, bytes);
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(&actual, expected, "bytes={bytes:02x?}");
}

fn dwords(values: [u32; 4]) -> [u8; 16] {
    core::array::from_fn(|index| values[index / 4].to_le_bytes()[index % 4])
}

fn qwords(values: [u64; 2]) -> [u8; 16] {
    core::array::from_fn(|index| values[index / 8].to_le_bytes()[index % 8])
}

fn add_dwords(left: [u32; 8], right: [u32; 8]) -> [u8; 32] {
    core::array::from_fn(|index| {
        let lane = index / 4;
        left[lane].wrapping_add(right[lane]).to_le_bytes()[index % 4]
    })
}

fn dword_bytes(values: [u32; 8]) -> [u8; 32] {
    core::array::from_fn(|index| values[index / 4].to_le_bytes()[index % 4])
}

#[test]
fn wide_binary_uses_independent_halves_and_narrow_clears_the_destination_high() {
    let left_words = core::array::from_fn(|index| (index as u32 + 1).wrapping_mul(0x0102_0304));
    let right_words = core::array::from_fn(|index| (index as u32 + 9).wrapping_mul(0x1020_3040));
    let left = dword_bytes(left_words);
    let right = dword_bytes(right_words);
    let result = add_dwords(left_words, right_words);
    let mut before = state(&Fixture::new(CAPACITY));
    before.q[1].copy_from_slice(&left[..16]);
    before.q[17].copy_from_slice(&left[16..]);
    before.q[3].copy_from_slice(&right[..16]);
    before.q[19].copy_from_slice(&right[16..]);

    let mut fixture = Fixture::new(CAPACITY);
    let mut expected = finish(&before, 4);
    expected.q[2].copy_from_slice(&result[..16]);
    expected.q[18].copy_from_slice(&result[16..]);
    execute(&mut fixture, &before, &[0xc5, 0xf5, 0xfe, 0xd3], &expected);

    expected.q[18] = [0; 16];
    execute(&mut fixture, &before, &[0xc5, 0xf1, 0xfe, 0xd3], &expected);
}

#[test]
fn wide_memory_transfers_and_aligned_faults_cover_all_32_bytes() {
    let data: [u8; 32] =
        core::array::from_fn(|index| (index as u8).wrapping_mul(13).wrapping_add(7));
    let mut fixture = Fixture::new(CAPACITY);
    fixture.write_bytes(0x2000, &data);
    let mut before = state(&fixture);
    before.gpr[3] = 0x2000;
    before.gpr[1] = 0x3000;
    let mut expected = finish(&before, 8);
    expected.q[2].copy_from_slice(&data[..16]);
    expected.q[18].copy_from_slice(&data[16..]);
    execute(
        &mut fixture,
        &before,
        &[0xc5, 0xfd, 0x6f, 0x13, 0xc5, 0xfd, 0x7f, 0x11],
        &expected,
    );
    assert_eq!(&fixture.bytes()[0x3000..0x3020], &data);

    let code = fixture.code(PC, &[0xc5, 0xfd, 0x6f, 0x13]);
    before.gpr[3] = 0x2010;
    let mut actual = before.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("32-byte alignment requirement was ignored")
    };
    assert_eq!(fault.signal(), libc::SIGSEGV);
    assert_ne!(actual.exit, before.exit);
    actual.exit = before.exit;
    assert_eq!(actual, before);
}

#[test]
fn wide_memory_binary_reads_the_second_half_at_plus_sixteen() {
    let left_words = core::array::from_fn(|index| (index as u32 + 3) * 0x1020_3040);
    let data_words = core::array::from_fn(|index| (index as u32 + 5) * 0x0102_0304);
    let left = dword_bytes(left_words);
    let data = dword_bytes(data_words);
    let result = add_dwords(left_words, data_words);
    let mut fixture = Fixture::new(CAPACITY);
    fixture.write_bytes(0x2000, &data);
    let mut before = state(&fixture);
    before.gpr[3] = 0x2000;
    before.q[1].copy_from_slice(&left[..16]);
    before.q[17].copy_from_slice(&left[16..]);
    let mut expected = finish(&before, 4);
    expected.q[2].copy_from_slice(&result[..16]);
    expected.q[18].copy_from_slice(&result[16..]);
    execute(&mut fixture, &before, &[0xc5, 0xf5, 0xfe, 0x13], &expected);
}

#[test]
fn movemask_merges_all_32_sign_bits() {
    let mut input = [0u8; 32];
    for index in [0, 15, 16, 31] {
        input[index] = 0x80;
    }
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = state(&fixture);
    before.q[3].copy_from_slice(&input[..16]);
    before.q[19].copy_from_slice(&input[16..]);
    let mut expected = finish(&before, 4);
    expected.gpr[2] = 0x8001_8001;
    execute(&mut fixture, &before, &[0xc5, 0xfd, 0xd7, 0xd3], &expected);
    every_brk_recovers_original_or_complete(
        &mut fixture,
        "vpmovmskb",
        &[0xc5, 0xfd, 0xd7, 0xd3],
        &before,
        &expected,
        None,
    );
}

#[test]
fn ptest_combines_flags_from_both_halves() {
    let cases = [
        ("all-zero left", [0u8; 32], [0xff; 32]),
        ("all-one left and zero right", [0xff; 32], [0; 32]),
        (
            "upper zero test does not hide lower nonzero",
            core::array::from_fn(|index| if index < 16 { 0 } else { 0xff }),
            core::array::from_fn(|index| if index < 16 { 0xff } else { 0 }),
        ),
        (
            "upper carry test does not hide lower carry clear",
            core::array::from_fn(|index| if index < 16 { 0xff } else { 0 }),
            [0xff; 32],
        ),
    ];
    for (name, left, right) in cases {
        let mut before = state(&Fixture::new(CAPACITY));
        before.q[1].copy_from_slice(&left[..16]);
        before.q[17].copy_from_slice(&left[16..]);
        before.q[3].copy_from_slice(&right[..16]);
        before.q[19].copy_from_slice(&right[16..]);
        let mut fixture = Fixture::new(CAPACITY);
        for (opcode, prefix) in [
            (0x17, 0x7d),
            (0x0e, 0x7d),
            (0x0f, 0x7d),
            (0x17, 0x79),
            (0x0e, 0x79),
            (0x0f, 0x79),
        ] {
            let bytes = if prefix & 4 != 0 { 32 } else { 16 };
            let carry = (0..bytes).all(|index| !left[index] & right[index] == 0);
            let zero = (0..bytes).all(|index| left[index] & right[index] == 0);
            let mut expected = finish(&before, 5);
            expected.flags = (expected.flags & !0x8d5) | u64::from(carry) | (u64::from(zero) << 6);
            expected.deferred = [0; 4];
            execute(
                &mut fixture,
                &before,
                &[0xc4, 0xe2, prefix, opcode, 0xcb],
                &expected,
            );
            assert_eq!(
                expected.flags & 0x41,
                (u64::from(zero) << 6) | u64::from(carry),
                "{name}"
            );
        }
    }
}

#[test]
fn widening_uses_the_matching_source_slice_for_each_half() {
    let source = [0x80, 0x7f, 1, 0xff, 2, 0xfe, 3, 0xfd];
    let widened = source.map(|value| (value as i8) as i32 as u32);
    let mut before = state(&Fixture::new(CAPACITY));
    before.q[3][..8].copy_from_slice(&source);
    let mut expected = finish(&before, 5);
    expected.q[2] = dwords(widened[..4].try_into().unwrap());
    expected.q[18] = dwords(widened[4..].try_into().unwrap());
    let mut fixture = Fixture::new(CAPACITY);
    execute(
        &mut fixture,
        &before,
        &[0xc4, 0xe2, 0x7d, 0x21, 0xd3],
        &expected,
    );

    let words = [1u16, 2, 0x8000, 0xffff];
    let source: [u8; 8] = core::array::from_fn(|index| words[index / 2].to_le_bytes()[index % 2]);
    before.q[3][..8].copy_from_slice(&source);
    let widened = words.map(u64::from);
    expected = finish(&before, 5);
    expected.q[2] = qwords(widened[..2].try_into().unwrap());
    expected.q[18] = qwords(widened[2..].try_into().unwrap());
    execute(
        &mut fixture,
        &before,
        &[0xc4, 0xe2, 0x7d, 0x34, 0xd3],
        &expected,
    );
}

fn every_brk_recovers_original_or_complete(
    fixture: &mut Fixture,
    name: &str,
    bytes: &[u8],
    before: &Frame,
    expected: &Frame,
    memory: Option<(usize, &[u8], &[u8])>,
) {
    let artifact = Fixture::artifact(PC, bytes, target());
    let completed = std::cell::Cell::new(0usize);
    let check_memory = |fixture: &Fixture, offset: usize, committed: bool| {
        if let Some((address, original, after)) = memory {
            assert_eq!(original.len(), after.len(), "{name} memory model length");
            let wanted = if committed { after } else { original };
            assert_eq!(
                &fixture.bytes()[address..address + original.len()],
                wanted,
                "partial memory commit: {name} offset={offset}"
            );
        }
    };
    fixture.for_each_trap_word(
        &artifact,
        TrapConfig::new(name).capture_trapped(),
        |fixture| {
            if let Some((address, original, _)) = memory {
                fixture.write_bytes(address, original);
            }
            (before.clone(), ())
        },
        |fixture, offset, actual, ()| {
            let committed = if actual == *expected {
                true
            } else {
                assert_eq!(
                    &actual, before,
                    "partial vector commit: {name} offset={offset}"
                );
                false
            };
            check_memory(fixture, offset, committed);
            completed.set(completed.get() + usize::from(committed));
        },
        |fixture, offset, actual, ()| {
            assert_eq!(&actual, expected, "{name} offset={offset}");
            check_memory(fixture, offset, true);
            completed.set(completed.get() + 1);
        },
    );
    let completed = completed.get();
    assert!(completed > 0, "{name} produced no committed recovery point");
    eprintln!("YMM {name} BRK committed={completed}");
}

#[test]
fn every_wide_brk_recovers_original_or_complete_ymm_state() {
    let left_words = core::array::from_fn(|index| (index as u32 + 1).wrapping_mul(0x0102_0304));
    let right_words = core::array::from_fn(|index| (index as u32 + 9).wrapping_mul(0x1020_3040));
    let left = dword_bytes(left_words);
    let right = dword_bytes(right_words);
    let result = add_dwords(left_words, right_words);
    let mut fixture = Fixture::new(CAPACITY);
    fixture.write_bytes(0x2000, &right);
    let mut before = state(&fixture);
    before.gpr[3] = 0x2000;
    before.q[1].copy_from_slice(&left[..16]);
    before.q[17].copy_from_slice(&left[16..]);
    before.q[3].copy_from_slice(&right[..16]);
    before.q[19].copy_from_slice(&right[16..]);
    let mut expected = finish(&before, 4);
    expected.q[2].copy_from_slice(&result[..16]);
    expected.q[18].copy_from_slice(&result[16..]);
    for (name, bytes) in [
        ("register", &[0xc5, 0xf5, 0xfe, 0xd3][..]),
        ("memory", &[0xc5, 0xf5, 0xfe, 0x13][..]),
    ] {
        every_brk_recovers_original_or_complete(
            &mut fixture,
            name,
            bytes,
            &before,
            &expected,
            None,
        );
    }
}

#[test]
fn zero_upper_and_zero_all_have_distinct_architectural_scope() {
    let before = state(&Fixture::new(CAPACITY));
    let mut fixture = Fixture::new(CAPACITY);
    let mut expected = finish(&before, 3);
    expected.q[16..].fill([0; 16]);
    execute(&mut fixture, &before, &[0xc5, 0xf8, 0x77], &expected);
    expected.q.fill([0; 16]);
    execute(&mut fixture, &before, &[0xc5, 0xfc, 0x77], &expected);
}
