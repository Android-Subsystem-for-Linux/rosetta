//! MOVDDUP/MOVSHDUP/MOVSLDUP 的实际读取宽度与重复结果。
use super::*;
use crate::ir::VectorDuplicate;

fn duplicate(kind: VectorDuplicate, source: [u8; 16]) -> [u8; 16] {
    match kind {
        VectorDuplicate::LowDoubles => core::array::from_fn(|index| source[index % 8]),
        VectorDuplicate::EvenWords => core::array::from_fn(|index| {
            let lane = [0, 0, 2, 2][index / 4];
            source[lane * 4 + index % 4]
        }),
        VectorDuplicate::OddWords => core::array::from_fn(|index| {
            let lane = [1, 1, 3, 3][index / 4];
            source[lane * 4 + index % 4]
        }),
    }
}

fn forms(kind: VectorDuplicate) -> (u8, u8, u8) {
    match kind {
        VectorDuplicate::LowDoubles => (0xf2, 0xfb, 0xff),
        VectorDuplicate::EvenWords | VectorDuplicate::OddWords => (0xf3, 0xfa, 0xfe),
    }
}

fn duplicate_cases(
    before: &Frame,
    source: [u32; 8],
    kind: VectorDuplicate,
) -> Vec<(Vec<u8>, Frame)> {
    let (legacy, narrow, wide) = forms(kind);
    let opcode = if kind == VectorDuplicate::OddWords {
        0x16
    } else {
        0x12
    };
    let mut cases = Vec::new();
    for (prefix, vex, upper) in [
        (legacy, false, false),
        (narrow, true, false),
        (wide, true, true),
    ] {
        for memory in [false, true] {
            let modrm = if memory { 0x13 } else { 0xd3 };
            let bytes = if vex {
                vec![0xc5, prefix, opcode, modrm]
            } else {
                vec![prefix, 0x0f, opcode, modrm]
            };
            let mut expected = finish(before, bytes.len());
            expected.q[2] = duplicate(kind, dwords(source[..4].try_into().unwrap()));
            if vex {
                expected.q[18] = if upper {
                    duplicate(kind, dwords(source[4..].try_into().unwrap()))
                } else {
                    [0; 16]
                };
            }
            cases.push((bytes, expected));
        }
    }
    cases
}

#[test]
fn duplicate_forms_use_the_matching_lanes_and_read_widths() {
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
    let mut fixture = Fixture::new(CAPACITY);
    fixture.write_bytes(0x2000, &dword_bytes(source));
    let mut before = state(&fixture);
    before.gpr[3] = 0x2000;
    before.q[3] = dwords(source[..4].try_into().unwrap());
    before.q[19] = dwords(source[4..].try_into().unwrap());
    for kind in [
        VectorDuplicate::LowDoubles,
        VectorDuplicate::EvenWords,
        VectorDuplicate::OddWords,
    ] {
        for (bytes, expected) in duplicate_cases(&before, source, kind) {
            execute(&mut fixture, &before, &bytes, &expected);
        }
    }

    let value = 0x0123_4567_89ab_cdef_u64;
    fixture.write_bytes(CAPACITY - 8, &value.to_le_bytes());
    before.gpr[3] = CAPACITY as u64 - 8;
    let mut expected = finish(&before, 4);
    expected.q[2] = qwords([value, value]);
    expected.q[18] = [0; 16];
    execute(&mut fixture, &before, &[0xc5, 0xfb, 0x12, 0x13], &expected);
}

#[test]
fn every_duplicate_brk_recovers_original_or_complete_state() {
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
    let original = dword_bytes(source);
    let mut fixture = Fixture::new(CAPACITY);
    fixture.write_bytes(0x2000, &original);
    let mut before = state(&fixture);
    before.gpr[3] = 0x2000;
    before.q[3] = dwords(source[..4].try_into().unwrap());
    before.q[19] = dwords(source[4..].try_into().unwrap());
    for kind in [
        VectorDuplicate::LowDoubles,
        VectorDuplicate::EvenWords,
        VectorDuplicate::OddWords,
    ] {
        for (bytes, expected) in duplicate_cases(&before, source, kind) {
            every_brk_recovers_original_or_complete(
                &mut fixture,
                "duplicate",
                &bytes,
                &before,
                &expected,
                Some((0x2000, &original, &original)),
            );
        }
    }
}
