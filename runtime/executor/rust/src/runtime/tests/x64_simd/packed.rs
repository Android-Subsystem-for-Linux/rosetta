//! 打包饱和、PSADBW 与 MOVLHPS/MOVHLPS 的独立边界。
use super::*;

fn words(values: [u16; 8]) -> [u8; 16] {
    core::array::from_fn(|index| values[index / 2].to_le_bytes()[index % 2])
}

fn dwords(values: [u32; 4]) -> [u8; 16] {
    core::array::from_fn(|index| values[index / 4].to_le_bytes()[index % 4])
}

fn check(opcode: u16, left: [u8; 16], right: [u8; 16], output: [u8; 16]) {
    let mut fixture = Fixture::new(CAPACITY);
    let instruction = encoding(Some(0x66), opcode, 3, 7, false, false);
    let code = fixture.code(PC, &instruction);
    let mut before = state(&fixture);
    before.q[3] = left;
    before.q[7] = right;
    let mut expected = finish(&before, instruction.len());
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
fn pack_signed_and_unsigned_saturation_and_psadbw_are_independent() {
    let left = words([0x7fff, 0x8000, 0x0080, 0xff80, 0x0100, 0xff00, 1, 0xffff]);
    let right = words([0; 8]);
    check(
        0x63,
        left,
        right,
        [
            0x7f, 0x80, 0x7f, 0x80, 0x7f, 0x80, 1, 0xff, 0, 0, 0, 0, 0, 0, 0, 0,
        ],
    );
    check(
        0x67,
        left,
        right,
        [0xff, 0, 0x80, 0, 0xff, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    );
    check(
        0x382b,
        dwords([0x7fff_ffff, 0x8000_0000, 0x0001_0000, 0xffff_0000]),
        dwords([0; 4]),
        [0xff, 0xff, 0, 0, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    );

    let left = core::array::from_fn(|index| index as u8);
    let right = [1_u8; 16];
    let mut expected = [0_u8; 16];
    expected[..8].copy_from_slice(&22_u64.to_le_bytes());
    expected[8..].copy_from_slice(&84_u64.to_le_bytes());
    check(0xf6, left, right, expected);
}

#[test]
fn move_low_high_covers_all_registers_aliases_and_pd_forms() {
    for prefix in [None] {
        for opcode in [0x12, 0x16] {
            for destination in 0..16 {
                for source in [destination, (destination + 5) % 16] {
                    let mut fixture = Fixture::new(CAPACITY);
                    let instruction = encoding(prefix, opcode, destination, source, false, false);
                    let code = fixture.code(PC, &instruction);
                    let mut before = state(&fixture);
                    before.q[destination as usize] = vector(0, 0x17);
                    before.q[source as usize] = vector(1, 0x83);
                    let mut expected = finish(&before, instruction.len());
                    if opcode == 0x12 {
                        expected.q[destination as usize][..8]
                            .copy_from_slice(&before.q[source as usize][8..]);
                    } else {
                        expected.q[destination as usize][8..]
                            .copy_from_slice(&before.q[source as usize][..8]);
                    }
                    let mut actual = before;
                    assert_eq!(
                        fixture.execute(&code, &mut actual),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "prefix={prefix:?} opcode={opcode:#x} destination={destination} source={source}"
                    );
                    assert_eq!(actual, expected);
                }
            }
        }
    }
}
