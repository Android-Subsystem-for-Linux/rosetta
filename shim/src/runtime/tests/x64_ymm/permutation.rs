//! YMM 广播、跨 lane 排列及其精确提交恢复。
use super::*;

fn permutation_half(
    control: u8,
    left_low: [u8; 16],
    left_high: [u8; 16],
    right_low: [u8; 16],
    right_high: [u8; 16],
) -> [u8; 16] {
    if control & 8 != 0 {
        return [0; 16];
    }
    [left_low, left_high, right_low, right_high][usize::from(control & 3)]
}

#[test]
fn permutation_uses_controlled_original_halves() {
    let left_low = core::array::from_fn(|index| (index as u8).wrapping_add(0x10));
    let left_high = core::array::from_fn(|index| (index as u8).wrapping_add(0x20));
    let right_low = core::array::from_fn(|index| (index as u8).wrapping_add(0x40));
    let right_high = core::array::from_fn(|index| (index as u8).wrapping_add(0x50));
    let mut before = state(&Fixture::new(CAPACITY));
    before.q[1] = left_low;
    before.q[17] = left_high;
    before.q[3] = right_low;
    before.q[19] = right_high;
    let mut fixture = Fixture::new(CAPACITY);

    for opcode in [0x06, 0x46] {
        for control in 0..=u8::MAX {
            let mut expected = finish(&before, 6);
            expected.q[2] = permutation_half(control, left_low, left_high, right_low, right_high);
            expected.q[18] =
                permutation_half(control >> 4, left_low, left_high, right_low, right_high);
            execute(
                &mut fixture,
                &before,
                &[0xc4, 0xe3, 0x75, opcode, 0xd3, control],
                &expected,
            );
        }
    }

    let mut expected = finish(&before, 6);
    expected.q[1] = left_high;
    expected.q[17] = right_high;
    execute(
        &mut fixture,
        &before,
        &[0xc4, 0xe3, 0x75, 0x06, 0xcb, 0x31],
        &expected,
    );

    for opcode in [0x18, 0x38] {
        expected = finish(&before, 6);
        expected.q[2] = left_low;
        expected.q[18] = right_low;
        execute(
            &mut fixture,
            &before,
            &[0xc4, 0xe3, 0x75, opcode, 0xd3, 1],
            &expected,
        );
        expected = finish(&before, 6);
        expected.q[2] = right_low;
        expected.q[18] = left_high;
        execute(
            &mut fixture,
            &before,
            &[0xc4, 0xe3, 0x75, opcode, 0xd3, 0],
            &expected,
        );
        expected = finish(&before, 6);
        expected.q[1] = left_low;
        expected.q[17] = right_low;
        execute(
            &mut fixture,
            &before,
            &[0xc4, 0xe3, 0x75, opcode, 0xcb, 1],
            &expected,
        );
    }

    fixture.write_bytes(0x2000, &right_low);
    fixture.write_bytes(0x2010, &right_high);
    before.gpr[3] = 0x2000;
    expected = finish(&before, 6);
    expected.q[2] = left_low;
    expected.q[18] = right_high;
    execute(
        &mut fixture,
        &before,
        &[0xc4, 0xe3, 0x75, 0x06, 0x13, 0x30],
        &expected,
    );
    expected = finish(&before, 6);
    expected.q[2] = right_low;
    expected.q[18] = left_high;
    execute(
        &mut fixture,
        &before,
        &[0xc4, 0xe3, 0x75, 0x18, 0x13, 0],
        &expected,
    );

    for opcode in [0x19, 0x39] {
        expected = finish(&before, 6);
        expected.q[2] = left_high;
        expected.q[18] = [0; 16];
        execute(
            &mut fixture,
            &before,
            &[0xc4, 0xe3, 0x7d, opcode, 0xca, 1],
            &expected,
        );
    }
    expected = finish(&before, 6);
    expected.q[1] = left_high;
    expected.q[17] = [0; 16];
    execute(
        &mut fixture,
        &before,
        &[0xc4, 0xe3, 0x7d, 0x19, 0xc9, 1],
        &expected,
    );

    expected = finish(&before, 6);
    execute(
        &mut fixture,
        &before,
        &[0xc4, 0xe3, 0x7d, 0x19, 0x0b, 0],
        &expected,
    );
    assert_eq!(&fixture.bytes()[0x2000..0x2010], &left_low);
}

fn permuted_dwords(indices: [u32; 8], source: [u32; 8]) -> [u32; 8] {
    core::array::from_fn(|lane| source[(indices[lane] & 7) as usize])
}

#[test]
fn permute32_masks_dynamic_indices_and_preserves_original_inputs() {
    let source = [
        0x0011_2233,
        0x4455_6677,
        0x8899_aabb,
        0xccdd_eeff,
        0x0123_4567,
        0x89ab_cdef,
        0xf0e0_d0c0,
        0xb0a0_9080,
    ];
    let patterns: [[u32; 8]; 5] = [
        [0, 1, 2, 3, 4, 5, 6, 7],
        [7, 6, 5, 4, 3, 2, 1, 0],
        [0; 8],
        [3, 4, 1, 6, 0, 7, 2, 5],
        [0x8000_0007, 0xffff_fffe, 6, 5, 4, 3, 2, 1],
    ];
    let mut fixture = Fixture::new(CAPACITY);
    fixture.write_bytes(0x2000, &dword_bytes(source));
    let mut before = state(&fixture);
    before.gpr[3] = 0x2000;
    before.q[3] = dwords(source[..4].try_into().unwrap());
    before.q[19] = dwords(source[4..].try_into().unwrap());

    for indices in patterns {
        before.q[1] = dwords(indices[..4].try_into().unwrap());
        before.q[17] = dwords(indices[4..].try_into().unwrap());
        let result = permuted_dwords(indices, source);
        for (opcode, modrm) in [(0x36, 0xd3), (0x16, 0xd3), (0x36, 0x13)] {
            let mut expected = finish(&before, 5);
            expected.q[2] = dwords(result[..4].try_into().unwrap());
            expected.q[18] = dwords(result[4..].try_into().unwrap());
            execute(
                &mut fixture,
                &before,
                &[0xc4, 0xe2, 0x75, opcode, modrm],
                &expected,
            );
        }
    }

    let indices = [7, 6, 5, 4, 3, 2, 1, 0];
    before.q[1] = dwords(indices[..4].try_into().unwrap());
    before.q[17] = dwords(indices[4..].try_into().unwrap());
    let result = permuted_dwords(indices, source);
    let mut expected = finish(&before, 5);
    expected.q[3] = dwords(result[..4].try_into().unwrap());
    expected.q[19] = dwords(result[4..].try_into().unwrap());
    execute(
        &mut fixture,
        &before,
        &[0xc4, 0xe2, 0x75, 0x36, 0xdb],
        &expected,
    );
    expected = finish(&before, 5);
    expected.q[1] = dwords(result[..4].try_into().unwrap());
    expected.q[17] = dwords(result[4..].try_into().unwrap());
    execute(
        &mut fixture,
        &before,
        &[0xc4, 0xe2, 0x75, 0x36, 0xcb],
        &expected,
    );
}

fn permuted_qwords(control: u8, source: [u64; 4]) -> [u64; 4] {
    core::array::from_fn(|lane| source[usize::from((control >> (lane * 2)) & 3)])
}

#[test]
fn permute64_uses_all_original_qwords() {
    let source = [
        0x0011_2233_4455_6677,
        0x8899_aabb_ccdd_eeff,
        0x0123_4567_89ab_cdef,
        0xf0e0_d0c0_b0a0_9080,
    ];
    let mut fixture = Fixture::new(CAPACITY);
    let mut memory = [0u8; 32];
    memory[..16].copy_from_slice(&qwords(source[..2].try_into().unwrap()));
    memory[16..].copy_from_slice(&qwords(source[2..].try_into().unwrap()));
    fixture.write_bytes(0x2000, &memory);
    let mut before = state(&fixture);
    before.gpr[3] = 0x2000;
    before.q[3] = qwords(source[..2].try_into().unwrap());
    before.q[19] = qwords(source[2..].try_into().unwrap());

    for (opcode, modrm) in [(0x00, 0xd3), (0x01, 0xd3), (0x00, 0x13)] {
        for control in 0..=u8::MAX {
            let result = permuted_qwords(control, source);
            let mut expected = finish(&before, 6);
            expected.q[2] = qwords(result[..2].try_into().unwrap());
            expected.q[18] = qwords(result[2..].try_into().unwrap());
            execute(
                &mut fixture,
                &before,
                &[0xc4, 0xe3, 0xfd, opcode, modrm, control],
                &expected,
            );
        }
    }

    let result = permuted_qwords(0x1b, source);
    let mut expected = finish(&before, 6);
    expected.q[3] = qwords(result[..2].try_into().unwrap());
    expected.q[19] = qwords(result[2..].try_into().unwrap());
    execute(
        &mut fixture,
        &before,
        &[0xc4, 0xe3, 0xfd, 0x00, 0xdb, 0x1b],
        &expected,
    );
}

#[test]
fn cross_lane_permutations_require_the_256_bit_encoding() {
    for (prefix, opcode) in [
        (0xf1, 0x00),
        (0xf1, 0x01),
        (0x71, 0x06),
        (0x71, 0x46),
        (0x71, 0x18),
        (0x71, 0x38),
        (0x71, 0x19),
        (0x71, 0x39),
    ] {
        let bytes = [0xc4, 0xe3, prefix, opcode, 0xd3, 0];
        let source = Source::new(Isa::X64, PC, &bytes[..]).unwrap();
        assert!(
            Compiler::compile(source, target()).is_err(),
            "VEX.L=0 was accepted: {bytes:02x?}"
        );
    }
    for opcode in [0x36, 0x16] {
        let bytes = [0xc4, 0xe2, 0x71, opcode, 0xd3];
        let source = Source::new(Isa::X64, PC, &bytes[..]).unwrap();
        assert!(
            Compiler::compile(source, target()).is_err(),
            "VEX.L=0 was accepted: {bytes:02x?}"
        );
    }
}

#[test]
fn broadcast_reuses_the_same_scalar_and_memory_address() {
    let scalar = 0x3f80_0000u32;
    let packed = dwords([scalar; 4]);
    let mut before = state(&Fixture::new(CAPACITY));
    before.q[3][..4].copy_from_slice(&scalar.to_le_bytes());
    let mut fixture = Fixture::new(CAPACITY);
    let mut expected = finish(&before, 5);
    expected.q[2] = packed;
    expected.q[18] = [0; 16];
    execute(
        &mut fixture,
        &before,
        &[0xc4, 0xe2, 0x79, 0x18, 0xd3],
        &expected,
    );
    expected.q[18] = packed;
    execute(
        &mut fixture,
        &before,
        &[0xc4, 0xe2, 0x7d, 0x18, 0xd3],
        &expected,
    );

    fixture.write_bytes(0x2000, &scalar.to_le_bytes());
    before.gpr[3] = 0x2000;
    expected = finish(&before, 5);
    expected.q[2] = packed;
    expected.q[18] = packed;
    execute(
        &mut fixture,
        &before,
        &[0xc4, 0xe2, 0x7d, 0x18, 0x13],
        &expected,
    );

    let scalar = 0x4000_0000_0000_0000u64;
    before.q[3][..8].copy_from_slice(&scalar.to_le_bytes());
    let packed = qwords([scalar; 2]);
    expected = finish(&before, 5);
    expected.q[2] = packed;
    expected.q[18] = packed;
    execute(
        &mut fixture,
        &before,
        &[0xc4, 0xe2, 0x7d, 0x19, 0xd3],
        &expected,
    );

    let data = core::array::from_fn(|index| (index as u8).wrapping_add(0x31));
    fixture.write_bytes(0x2000, &data);
    expected = finish(&before, 5);
    expected.q[2] = data;
    expected.q[18] = data;
    for opcode in [0x1a, 0x5a] {
        execute(
            &mut fixture,
            &before,
            &[0xc4, 0xe2, 0x7d, opcode, 0x13],
            &expected,
        );
    }

    before.q[3] = data;
    for (opcode, bytes) in [(0x78, 1), (0x79, 2), (0x58, 4), (0x59, 8)] {
        let packed = core::array::from_fn(|index| data[index % bytes]);
        for (prefix, high) in [(0x79, [0; 16]), (0x7d, packed)] {
            expected = finish(&before, 5);
            expected.q[2] = packed;
            expected.q[18] = high;
            execute(
                &mut fixture,
                &before,
                &[0xc4, 0xe2, prefix, opcode, 0xd3],
                &expected,
            );
        }
        expected = finish(&before, 5);
        expected.q[2] = packed;
        expected.q[18] = packed;
        execute(
            &mut fixture,
            &before,
            &[0xc4, 0xe2, 0x7d, opcode, 0x13],
            &expected,
        );
    }
}

#[test]
fn broadcast_128_requires_a_wide_memory_source() {
    for opcode in [0x1a, 0x5a] {
        for (prefix, modrm) in [(0x79, 0x13), (0x7d, 0xd3)] {
            let bytes = [0xc4, 0xe2, prefix, opcode, modrm];
            let source = Source::new(Isa::X64, PC, &bytes[..]).unwrap();
            assert!(
                Compiler::compile(source, target()).is_err(),
                "invalid broadcast was accepted: {bytes:02x?}"
            );
        }
    }
}

#[test]
fn every_broadcast_brk_recovers_original_or_complete_state() {
    let data: [u8; 32] = core::array::from_fn(|index| (index as u8).wrapping_add(0x31));
    let mut fixture = Fixture::new(CAPACITY);
    fixture.write_bytes(0x2000, &data);
    let mut before = state(&fixture);
    before.gpr[3] = 0x2000;
    for (name, opcode, bytes) in [
        ("broadcast-byte", 0x78, 1),
        ("broadcast-word", 0x79, 2),
        ("broadcast-dword", 0x58, 4),
        ("broadcast-qword", 0x59, 8),
    ] {
        let packed = core::array::from_fn(|index| data[index % bytes]);
        let mut expected = finish(&before, 5);
        expected.q[2] = packed;
        expected.q[18] = packed;
        every_brk_recovers_original_or_complete(
            &mut fixture,
            name,
            &[0xc4, 0xe2, 0x7d, opcode, 0x13],
            &before,
            &expected,
            Some((0x2000, &data, &data)),
        );
    }
    let block: [u8; 16] = data[..16].try_into().unwrap();
    for opcode in [0x1a, 0x5a] {
        let mut expected = finish(&before, 5);
        expected.q[2] = block;
        expected.q[18] = block;
        every_brk_recovers_original_or_complete(
            &mut fixture,
            "broadcast-128",
            &[0xc4, 0xe2, 0x7d, opcode, 0x13],
            &before,
            &expected,
            Some((0x2000, &data, &data)),
        );
    }
}

#[test]
fn every_permutation_brk_recovers_original_or_complete_state() {
    let left_low = core::array::from_fn(|index| (index as u8).wrapping_add(0x10));
    let left_high = core::array::from_fn(|index| (index as u8).wrapping_add(0x20));
    let right_low = core::array::from_fn(|index| (index as u8).wrapping_add(0x40));
    let right_high = core::array::from_fn(|index| (index as u8).wrapping_add(0x50));
    let original: [u8; 32] = core::array::from_fn(|index| {
        if index < 16 {
            right_low[index]
        } else {
            right_high[index - 16]
        }
    });
    let mut after = original;
    after[..16].copy_from_slice(&left_low);
    let mut fixture = Fixture::new(CAPACITY);
    fixture.write_bytes(0x2000, &original);
    let mut before = state(&fixture);
    before.gpr[3] = 0x2000;
    before.q[1] = left_low;
    before.q[17] = left_high;
    before.q[3] = right_low;
    before.q[19] = right_high;

    let indices = [7, 6, 5, 4, 3, 2, 1, 0];
    let dword_source: [u32; 8] = core::array::from_fn(|lane| {
        let bytes = if lane < 4 {
            &right_low[lane * 4..lane * 4 + 4]
        } else {
            &right_high[(lane - 4) * 4..(lane - 4) * 4 + 4]
        };
        u32::from_le_bytes(bytes.try_into().unwrap())
    });
    let dword_result = permuted_dwords(indices, dword_source);
    let mut permute_before = before.clone();
    permute_before.q[1] = dwords(indices[..4].try_into().unwrap());
    permute_before.q[17] = dwords(indices[4..].try_into().unwrap());
    {
        let mut expected = finish(&permute_before, 5);
        expected.q[2] = dwords(dword_result[..4].try_into().unwrap());
        expected.q[18] = dwords(dword_result[4..].try_into().unwrap());
        for (opcode, modrm) in [(0x36, 0xd3), (0x16, 0xd3), (0x36, 0x13)] {
            every_brk_recovers_original_or_complete(
                &mut fixture,
                "permute32",
                &[0xc4, 0xe2, 0x75, opcode, modrm],
                &permute_before,
                &expected,
                Some((0x2000, &original, &original)),
            );
        }
    }

    let source = [
        u64::from_le_bytes(right_low[..8].try_into().unwrap()),
        u64::from_le_bytes(right_low[8..].try_into().unwrap()),
        u64::from_le_bytes(right_high[..8].try_into().unwrap()),
        u64::from_le_bytes(right_high[8..].try_into().unwrap()),
    ];
    let result = permuted_qwords(0x1b, source);
    {
        let mut expected = finish(&before, 6);
        expected.q[2] = qwords(result[..2].try_into().unwrap());
        expected.q[18] = qwords(result[2..].try_into().unwrap());
        for (opcode, modrm) in [(0x00, 0xd3), (0x01, 0xd3), (0x00, 0x13)] {
            every_brk_recovers_original_or_complete(
                &mut fixture,
                "permute64",
                &[0xc4, 0xe3, 0xfd, opcode, modrm, 0x1b],
                &before,
                &expected,
                Some((0x2000, &original, &original)),
            );
        }
    }

    let mut expected = finish(&before, 6);
    expected.q[2] = left_low;
    expected.q[18] = right_low;
    for opcode in [0x06, 0x46] {
        every_brk_recovers_original_or_complete(
            &mut fixture,
            "permute-register",
            &[0xc4, 0xe3, 0x75, opcode, 0xd3, 0x20],
            &before,
            &expected,
            None,
        );
    }
    expected.q[18] = right_high;
    every_brk_recovers_original_or_complete(
        &mut fixture,
        "permute-memory",
        &[0xc4, 0xe3, 0x75, 0x06, 0x13, 0x30],
        &before,
        &expected,
        Some((0x2000, &original, &original)),
    );

    expected = finish(&before, 6);
    expected.q[2] = right_low;
    expected.q[18] = left_high;
    for opcode in [0x18, 0x38] {
        every_brk_recovers_original_or_complete(
            &mut fixture,
            "insert-register",
            &[0xc4, 0xe3, 0x75, opcode, 0xd3, 0],
            &before,
            &expected,
            None,
        );
    }
    every_brk_recovers_original_or_complete(
        &mut fixture,
        "insert-memory",
        &[0xc4, 0xe3, 0x75, 0x18, 0x13, 0],
        &before,
        &expected,
        Some((0x2000, &original, &original)),
    );

    expected = finish(&before, 6);
    expected.q[2] = left_high;
    expected.q[18] = [0; 16];
    for opcode in [0x19, 0x39] {
        every_brk_recovers_original_or_complete(
            &mut fixture,
            "extract-register",
            &[0xc4, 0xe3, 0x7d, opcode, 0xca, 1],
            &before,
            &expected,
            None,
        );
    }
    expected = finish(&before, 6);
    every_brk_recovers_original_or_complete(
        &mut fixture,
        "extract-memory",
        &[0xc4, 0xe3, 0x7d, 0x19, 0x0b, 0],
        &before,
        &expected,
        Some((0x2000, &original, &after)),
    );
}
