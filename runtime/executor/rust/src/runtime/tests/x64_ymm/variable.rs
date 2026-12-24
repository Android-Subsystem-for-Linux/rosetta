//! VPERMILPS/VPERMILPD 变量索引的半部内选择与精确恢复。
use super::*;

fn permilps(indices: [u32; 8], source: [u32; 8]) -> [u32; 8] {
    core::array::from_fn(|lane| source[(lane / 4) * 4 + (indices[lane] & 3) as usize])
}

fn permilpd(indices: [u64; 4], source: [u64; 4]) -> [u64; 4] {
    core::array::from_fn(|lane| source[(lane / 2) * 2 + ((indices[lane] >> 1) & 1) as usize])
}

#[test]
fn variable_permil_selects_within_each_128_bit_half() {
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
    let patterns = [
        [0, 1, 2, 3, 0, 1, 2, 3],
        [3, 2, 1, 0, 3, 2, 1, 0],
        [0x8000_0003, 0xffff_fffe, 1, 0, 7, 6, 5, 4],
    ];
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = state(&fixture);
    before.gpr[3] = 0x2000;
    before.q[1] = dwords(source[..4].try_into().unwrap());
    before.q[17] = dwords(source[4..].try_into().unwrap());
    for indices in patterns {
        fixture.write_bytes(0x2000, &dword_bytes(indices));
        before.q[3] = dwords(indices[..4].try_into().unwrap());
        before.q[19] = dwords(indices[4..].try_into().unwrap());
        let result = permilps(indices, source);
        for (prefix, modrm) in [(0x71, 0xd3), (0x75, 0xd3), (0x71, 0x13), (0x75, 0x13)] {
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
                &[0xc4, 0xe2, prefix, 0x0c, modrm],
                &expected,
            );
        }
    }

    let indices = [3, 2, 1, 0, 3, 2, 1, 0];
    before.q[3] = dwords(indices[..4].try_into().unwrap());
    before.q[19] = dwords(indices[4..].try_into().unwrap());
    let result = permilps(indices, source);
    let mut expected = finish(&before, 5);
    expected.q[3] = dwords(result[..4].try_into().unwrap());
    expected.q[19] = dwords(result[4..].try_into().unwrap());
    execute(
        &mut fixture,
        &before,
        &[0xc4, 0xe2, 0x75, 0x0c, 0xdb],
        &expected,
    );
    expected = finish(&before, 5);
    expected.q[1] = dwords(result[..4].try_into().unwrap());
    expected.q[17] = dwords(result[4..].try_into().unwrap());
    execute(
        &mut fixture,
        &before,
        &[0xc4, 0xe2, 0x75, 0x0c, 0xcb],
        &expected,
    );
}

#[test]
fn variable_permilpd_uses_only_bit_one_of_each_qword_index() {
    let source = [
        0x0011_2233_4455_6677,
        0x8899_aabb_ccdd_eeff,
        0x0123_4567_89ab_cdef,
        0xf0e0_d0c0_b0a0_9080,
    ];
    let patterns = [
        [0, 2, 1, 3],
        [2, 0, 2, 0],
        [0xffff_ffff_ffff_fffd, 1, 3, 0x8000_0000_0000_0002],
    ];
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = state(&fixture);
    before.gpr[3] = 0x2000;
    before.q[1] = qwords(source[..2].try_into().unwrap());
    before.q[17] = qwords(source[2..].try_into().unwrap());
    for indices in patterns {
        fixture.write_bytes(0x2000, &qwords(indices[..2].try_into().unwrap()));
        fixture.write_bytes(0x2010, &qwords(indices[2..].try_into().unwrap()));
        before.q[3] = qwords(indices[..2].try_into().unwrap());
        before.q[19] = qwords(indices[2..].try_into().unwrap());
        let result = permilpd(indices, source);
        for (prefix, modrm) in [(0x71, 0xd3), (0x75, 0xd3), (0x71, 0x13), (0x75, 0x13)] {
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
                &[0xc4, 0xe2, prefix, 0x0d, modrm],
                &expected,
            );
        }
    }

    let indices = [2, 0, 2, 0];
    before.q[3] = qwords(indices[..2].try_into().unwrap());
    before.q[19] = qwords(indices[2..].try_into().unwrap());
    let result = permilpd(indices, source);
    let mut expected = finish(&before, 5);
    expected.q[3] = qwords(result[..2].try_into().unwrap());
    expected.q[19] = qwords(result[2..].try_into().unwrap());
    execute(
        &mut fixture,
        &before,
        &[0xc4, 0xe2, 0x75, 0x0d, 0xdb],
        &expected,
    );
}

#[test]
fn every_variable_permil_brk_recovers_original_or_complete_state() {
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
    let indices = [3, 2, 1, 0, 3, 2, 1, 0];
    let original = dword_bytes(indices);
    let result = permilps(indices, source);
    let mut fixture = Fixture::new(CAPACITY);
    fixture.write_bytes(0x2000, &original);
    let mut before = state(&fixture);
    before.gpr[3] = 0x2000;
    before.q[1] = dwords(source[..4].try_into().unwrap());
    before.q[17] = dwords(source[4..].try_into().unwrap());
    before.q[3] = dwords(indices[..4].try_into().unwrap());
    before.q[19] = dwords(indices[4..].try_into().unwrap());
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
            "permilps",
            &[0xc4, 0xe2, prefix, 0x0c, modrm],
            &before,
            &expected,
            Some((0x2000, &original, &original)),
        );
    }

    let source = [
        0x0011_2233_4455_6677,
        0x8899_aabb_ccdd_eeff,
        0x0123_4567_89ab_cdef,
        0xf0e0_d0c0_b0a0_9080,
    ];
    let indices = [2, 0, 2, 0];
    let low = qwords(indices[..2].try_into().unwrap());
    let high = qwords(indices[2..].try_into().unwrap());
    let mut original = [0; 32];
    original[..16].copy_from_slice(&low);
    original[16..].copy_from_slice(&high);
    let result = permilpd(indices, source);
    fixture.write_bytes(0x2000, &original);
    before.q[1] = qwords(source[..2].try_into().unwrap());
    before.q[17] = qwords(source[2..].try_into().unwrap());
    before.q[3] = low;
    before.q[19] = high;
    for (prefix, modrm) in [(0x71, 0xd3), (0x75, 0xd3), (0x71, 0x13), (0x75, 0x13)] {
        let mut expected = finish(&before, 5);
        expected.q[2] = qwords(result[..2].try_into().unwrap());
        expected.q[18] = if prefix & 4 != 0 {
            qwords(result[2..].try_into().unwrap())
        } else {
            [0; 16]
        };
        every_brk_recovers_original_or_complete(
            &mut fixture,
            "permilpd",
            &[0xc4, 0xe2, prefix, 0x0d, modrm],
            &before,
            &expected,
            Some((0x2000, &original, &original)),
        );
    }
}
