//! AVX2 逐 lane 变量移位的边界计数、符号与精确恢复。
use super::*;

#[derive(Clone, Copy)]
enum Direction {
    Left,
    Right,
    Arithmetic,
}

fn shift_dwords(direction: Direction, source: [u32; 8], count: [u32; 8]) -> [u32; 8] {
    core::array::from_fn(|lane| {
        let value = source[lane];
        let count = u64::from(count[lane]);
        match direction {
            Direction::Left if count < 32 => ((u64::from(value)) << count) as u32,
            Direction::Right if count < 32 => value >> count,
            Direction::Arithmetic => ((value as i32) >> count.min(31)) as u32,
            _ => 0,
        }
    })
}

fn shift_qwords(direction: Direction, source: [u64; 4], count: [u64; 4]) -> [u64; 4] {
    core::array::from_fn(|lane| {
        let value = source[lane];
        let count = count[lane];
        match direction {
            Direction::Left if count < 64 => value << count,
            Direction::Right if count < 64 => value >> count,
            _ => 0,
        }
    })
}

#[test]
fn variable_shifts_cover_per_lane_boundaries_and_aliases() {
    let source = [
        0x8000_0001,
        0x7fff_ffff,
        0xaaaa_5555,
        0x0123_4567,
        0xffff_0000,
        0x0000_ffff,
        0x8000_0000,
        0x4000_0000,
    ];
    let counts = [0, 1, 15, 31, 32, 33, 0x8000_0000, 0xffff_ffff];
    let mut fixture = Fixture::new(CAPACITY);
    fixture.write_bytes(0x2000, &dword_bytes(counts));
    let mut before = state(&fixture);
    before.gpr[3] = 0x2000;
    before.q[1] = dwords(source[..4].try_into().unwrap());
    before.q[17] = dwords(source[4..].try_into().unwrap());
    before.q[3] = dwords(counts[..4].try_into().unwrap());
    before.q[19] = dwords(counts[4..].try_into().unwrap());
    for (opcode, direction) in [
        (0x47, Direction::Left),
        (0x45, Direction::Right),
        (0x46, Direction::Arithmetic),
    ] {
        let result = shift_dwords(direction, source, counts);
        for (prefix, modrm) in [(0x71, 0xd3), (0x75, 0xd3), (0x75, 0x13)] {
            let mut expected = finish(&before, 5);
            expected.q[2] = dwords(result[..4].try_into().unwrap());
            expected.q[18] = if prefix & 4 != 0 {
                dwords(result[4..].try_into().unwrap())
            } else {
                [0; 16]
            };
            execute(
                &mut fixture,
                &before,
                &[0xc4, 0xe2, prefix, opcode, modrm],
                &expected,
            );
        }
    }

    let result = shift_dwords(Direction::Left, source, counts);
    let mut expected = finish(&before, 5);
    expected.q[1] = dwords(result[..4].try_into().unwrap());
    expected.q[17] = dwords(result[4..].try_into().unwrap());
    execute(
        &mut fixture,
        &before,
        &[0xc4, 0xe2, 0x75, 0x47, 0xcb],
        &expected,
    );
    expected = finish(&before, 5);
    expected.q[3] = dwords(result[..4].try_into().unwrap());
    expected.q[19] = dwords(result[4..].try_into().unwrap());
    execute(
        &mut fixture,
        &before,
        &[0xc4, 0xe2, 0x75, 0x47, 0xdb],
        &expected,
    );
}

#[test]
fn variable_qword_shifts_saturate_large_counts_before_narrowing() {
    let source = [
        0x8000_0000_0000_0001,
        0x7fff_ffff_ffff_ffff,
        0x0123_4567_89ab_cdef,
        0xf0e0_d0c0_b0a0_9080,
    ];
    let patterns = [
        [0, 1, 63, 64],
        [65, 0x1_0000_0000, 0xffff_ffff_ffff_ffff, 31],
    ];
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = state(&fixture);
    before.gpr[3] = 0x2000;
    before.q[1] = qwords(source[..2].try_into().unwrap());
    before.q[17] = qwords(source[2..].try_into().unwrap());
    for counts in patterns {
        let low = qwords(counts[..2].try_into().unwrap());
        let high = qwords(counts[2..].try_into().unwrap());
        fixture.write_bytes(0x2000, &low);
        fixture.write_bytes(0x2010, &high);
        before.q[3] = low;
        before.q[19] = high;
        for (opcode, direction) in [(0x47, Direction::Left), (0x45, Direction::Right)] {
            let result = shift_qwords(direction, source, counts);
            for (prefix, modrm) in [(0xf1, 0xd3), (0xf5, 0xd3), (0xf5, 0x13)] {
                let mut expected = finish(&before, 5);
                expected.q[2] = qwords(result[..2].try_into().unwrap());
                expected.q[18] = if prefix & 4 != 0 {
                    qwords(result[2..].try_into().unwrap())
                } else {
                    [0; 16]
                };
                execute(
                    &mut fixture,
                    &before,
                    &[0xc4, 0xe2, prefix, opcode, modrm],
                    &expected,
                );
            }
        }
    }

    let source = [
        0x8000_0000_0000_0001,
        0x7fff_ffff_ffff_ffff,
        0x0123_4567_89ab_cdef,
        0xf0e0_d0c0_b0a0_9080,
    ];
    let counts = [65, 0x1_0000_0000, 0xffff_ffff_ffff_ffff, 31];
    let low = qwords(counts[..2].try_into().unwrap());
    let high = qwords(counts[2..].try_into().unwrap());
    let mut original = [0; 32];
    original[..16].copy_from_slice(&low);
    original[16..].copy_from_slice(&high);
    fixture.write_bytes(0x2000, &original);
    before.q[1] = qwords(source[..2].try_into().unwrap());
    before.q[17] = qwords(source[2..].try_into().unwrap());
    before.q[3] = low;
    before.q[19] = high;
    for (opcode, direction) in [(0x47, Direction::Left), (0x45, Direction::Right)] {
        let result = shift_qwords(direction, source, counts);
        for (prefix, modrm) in [(0xf1, 0xd3), (0xf5, 0xd3), (0xf1, 0x13), (0xf5, 0x13)] {
            let mut expected = finish(&before, 5);
            expected.q[2] = qwords(result[..2].try_into().unwrap());
            expected.q[18] = if prefix & 4 != 0 {
                qwords(result[2..].try_into().unwrap())
            } else {
                [0; 16]
            };
            every_brk_recovers_original_or_complete(
                &mut fixture,
                "shift-qword",
                &[0xc4, 0xe2, prefix, opcode, modrm],
                &before,
                &expected,
                Some((0x2000, &original, &original)),
            );
        }
    }
}
#[test]
fn every_variable_shift_brk_recovers_original_or_complete_state() {
    let source = [
        0x8000_0001,
        0x7fff_ffff,
        0xaaaa_5555,
        0x0123_4567,
        0xffff_0000,
        0x0000_ffff,
        0x8000_0000,
        0x4000_0000,
    ];
    let counts = [0, 1, 15, 31, 32, 33, 0x8000_0000, 0xffff_ffff];
    let original = dword_bytes(counts);
    let mut fixture = Fixture::new(CAPACITY);
    fixture.write_bytes(0x2000, &original);
    let mut before = state(&fixture);
    before.gpr[3] = 0x2000;
    before.q[1] = dwords(source[..4].try_into().unwrap());
    before.q[17] = dwords(source[4..].try_into().unwrap());
    before.q[3] = dwords(counts[..4].try_into().unwrap());
    before.q[19] = dwords(counts[4..].try_into().unwrap());
    for (opcode, direction) in [
        (0x47, Direction::Left),
        (0x45, Direction::Right),
        (0x46, Direction::Arithmetic),
    ] {
        let result = shift_dwords(direction, source, counts);
        for (prefix, modrm) in [(0x71, 0xd3), (0x75, 0xd3), (0x71, 0x13), (0x75, 0x13)] {
            let mut expected = finish(&before, 5);
            expected.q[2] = dwords(result[..4].try_into().unwrap());
            expected.q[18] = if prefix & 4 != 0 {
                dwords(result[4..].try_into().unwrap())
            } else {
                [0; 16]
            };
            every_brk_recovers_original_or_complete(
                &mut fixture,
                "shift-dword",
                &[0xc4, 0xe2, prefix, opcode, modrm],
                &before,
                &expected,
                Some((0x2000, &original, &original)),
            );
        }
    }
}
