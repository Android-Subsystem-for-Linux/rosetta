//! 立即数 blend 的位宽、上下半部控制与精确恢复。
use super::*;

fn blend(control: u8, bytes: usize, left: [u8; 16], right: [u8; 16]) -> [u8; 16] {
    core::array::from_fn(|index| {
        if control & (1 << (index / bytes)) == 0 {
            left[index]
        } else {
            right[index]
        }
    })
}

#[test]
fn immediate_blend_covers_all_controls_and_upper_halves() {
    let left: [u8; 32] = core::array::from_fn(|index| (index as u8).wrapping_add(0x10));
    let right: [u8; 32] = core::array::from_fn(|index| (index as u8).wrapping_add(0x50));
    let mut before = state(&Fixture::new(CAPACITY));
    before.q[1].copy_from_slice(&left[..16]);
    before.q[17].copy_from_slice(&left[16..]);
    before.q[3].copy_from_slice(&right[..16]);
    before.q[19].copy_from_slice(&right[16..]);
    let mut fixture = Fixture::new(CAPACITY);
    for (opcode, bytes) in [(0x0c, 4), (0x0d, 8), (0x02, 4)] {
        for prefix in [0x71, 0x75] {
            for control in 0..=u8::MAX {
                let mut expected = finish(&before, 6);
                expected.q[2] = blend(
                    control,
                    bytes,
                    left[..16].try_into().unwrap(),
                    right[..16].try_into().unwrap(),
                );
                expected.q[18] = if prefix & 4 != 0 {
                    blend(
                        control >> (16 / bytes),
                        bytes,
                        left[16..].try_into().unwrap(),
                        right[16..].try_into().unwrap(),
                    )
                } else {
                    [0; 16]
                };
                execute(
                    &mut fixture,
                    &before,
                    &[0xc4, 0xe3, prefix, opcode, 0xd3, control],
                    &expected,
                );
            }
        }
    }
    for prefix in [0x71, 0x75] {
        for control in 0..=u8::MAX {
            let mut expected = finish(&before, 6);
            expected.q[2] = blend(
                control,
                2,
                left[..16].try_into().unwrap(),
                right[..16].try_into().unwrap(),
            );
            expected.q[18] = if prefix & 4 != 0 {
                // 256 位 VPBLENDW 上下半部复用同一 imm8[7:0]。
                blend(
                    control,
                    2,
                    left[16..].try_into().unwrap(),
                    right[16..].try_into().unwrap(),
                )
            } else {
                [0; 16]
            };
            execute(
                &mut fixture,
                &before,
                &[0xc4, 0xe3, prefix, 0x0e, 0xd3, control],
                &expected,
            );
        }
    }

    before.gpr[3] = 0x2000;
    fixture.write_bytes(0x2000, &right);
    for (opcode, bytes, control) in [
        (0x0c, 4, 0xa5),
        (0x0d, 8, 0xa5),
        (0x02, 4, 0xa5),
        (0x0e, 2, 0xa5),
    ] {
        let mut expected = finish(&before, 6);
        expected.q[2] = blend(
            control,
            bytes,
            left[..16].try_into().unwrap(),
            right[..16].try_into().unwrap(),
        );
        let upper_control = if bytes == 2 {
            control
        } else {
            control >> (16 / bytes)
        };
        expected.q[18] = blend(
            upper_control,
            bytes,
            left[16..].try_into().unwrap(),
            right[16..].try_into().unwrap(),
        );
        execute(
            &mut fixture,
            &before,
            &[0xc4, 0xe3, 0x75, opcode, 0x13, control],
            &expected,
        );
    }
}

#[test]
fn every_immediate_blend_brk_uses_the_matching_half_control() {
    let left: [u8; 32] = core::array::from_fn(|index| (index as u8).wrapping_add(0x10));
    let right: [u8; 32] = core::array::from_fn(|index| (index as u8).wrapping_add(0x50));
    let mut fixture = Fixture::new(CAPACITY);
    fixture.write_bytes(0x2000, &right);
    let mut before = state(&fixture);
    before.gpr[3] = 0x2000;
    before.q[1].copy_from_slice(&left[..16]);
    before.q[17].copy_from_slice(&left[16..]);
    before.q[3].copy_from_slice(&right[..16]);
    before.q[19].copy_from_slice(&right[16..]);
    for (opcode, bytes) in [(0x0c, 4), (0x0d, 8), (0x02, 4), (0x0e, 2)] {
        for (prefix, modrm) in [(0x71, 0xd3), (0x75, 0xd3), (0x71, 0x13), (0x75, 0x13)] {
            let control = 0xa5;
            let mut expected = finish(&before, 6);
            expected.q[2] = blend(
                control,
                bytes,
                left[..16].try_into().unwrap(),
                right[..16].try_into().unwrap(),
            );
            let upper_control = if bytes == 2 {
                control
            } else {
                control >> (16 / bytes)
            };
            expected.q[18] = if prefix & 4 != 0 {
                blend(
                    upper_control,
                    bytes,
                    left[16..].try_into().unwrap(),
                    right[16..].try_into().unwrap(),
                )
            } else {
                [0; 16]
            };
            every_brk_recovers_original_or_complete(
                &mut fixture,
                "blend",
                &[0xc4, 0xe3, prefix, opcode, modrm, control],
                &before,
                &expected,
                Some((0x2000, &right, &right)),
            );
        }
    }
}
