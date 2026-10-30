//! PINSRB/W/D/Q 的 lane 选择、精确宽度和完整目的保留。
use super::*;
use crate::ir::Width;

#[test]
fn insert_general_covers_every_lane_register_and_unaligned_memory_source() {
    let input = 0x0123_4567_89ab_cdef_u64;
    let mut fixture = Fixture::new(CAPACITY);
    for (opcode, width) in [
        (0x3a20, Width::Byte),
        (0x00c4, Width::Half),
        (0x3a22, Width::Word),
        (0x3a22, Width::Double),
    ] {
        let width_bytes = usize::from(width.bits() / 8);
        for destination in 0..16 {
            for lane in 0..16 / width_bytes {
                for memory in [false, true] {
                    let source = if memory { 3 } else { 5 };
                    let mut instruction = encoding(
                        Some(0x66),
                        opcode,
                        destination,
                        source,
                        memory,
                        width == Width::Double,
                    );
                    instruction.push(lane as u8 | 0x80);
                    let code = fixture.code(PC, &instruction);
                    let mut before = state(&fixture);
                    if memory {
                        fixture.write_bytes(SLOT as usize + 1, &input.to_le_bytes());
                        before.gpr[3] = SLOT + 1;
                    } else {
                        before.gpr[5] = input;
                    }
                    let mut expected = finish(&before, instruction.len());
                    expected.q[destination as usize][lane * width_bytes..(lane + 1) * width_bytes]
                        .copy_from_slice(&input.to_le_bytes()[..width_bytes]);
                    let mut actual = before;
                    assert_eq!(
                        fixture.execute(&code, &mut actual),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "opcode={opcode:#x} dst={destination} lane={lane} memory={memory}"
                    );
                    assert_eq!(
                        actual, expected,
                        "opcode={opcode:#x} dst={destination} lane={lane} memory={memory}"
                    );
                }
            }
        }
    }
}
