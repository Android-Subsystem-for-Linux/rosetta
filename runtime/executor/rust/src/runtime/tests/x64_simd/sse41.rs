//! SSE4.1 的选择、全零测试、扩展和立即数控制。
use super::*;
use crate::ir::Width;

fn select_expected(before: &Frame, destination: usize, source: [u8; 16], width: Width) -> Frame {
    let mut after = finish(before, 5);
    let bytes = usize::from(width.bits() / 8);
    let mask = before.q[0];
    for start in (0..16).step_by(bytes) {
        if mask[start + bytes - 1] & 0x80 != 0 {
            after.q[destination][start..start + bytes]
                .copy_from_slice(&source[start..start + bytes]);
        }
    }
    after
}

#[test]
fn blend_selects_by_sign_with_destination_source_and_mask_aliases() {
    for (opcode, width) in [
        (0x3810, Width::Byte),
        (0x3814, Width::Word),
        (0x3815, Width::Double),
    ] {
        for (destination, right, memory) in
            [(3, 7, false), (0, 7, false), (7, 0, false), (3, 3, true)]
        {
            let bytes = encoding(
                Some(0x66),
                opcode,
                destination as u8,
                right as u8,
                memory,
                false,
            );
            for pattern in 0..3 {
                let mut fixture = Fixture::new(CAPACITY);
                let code = fixture.code(PC, &bytes);
                let mut before = state(&fixture);
                before.q[0].fill(1);
                for lane in 0..16 / (width.bits() / 8) as usize {
                    let index =
                        lane * (width.bits() / 8) as usize + (width.bits() / 8 - 1) as usize;
                    before.q[0][index] = if lane % 3 == pattern { 0x81 } else { 1 };
                }
                let input = vector(9, 0x53);
                if memory {
                    fixture.write_bytes(SLOT as usize, &input);
                } else {
                    before.q[right] = input;
                }
                let expected = select_expected(&before, destination, input, width);
                let mut actual = before;
                assert_eq!(
                    fixture.execute(&code, &mut actual),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
                assert_eq!(
                    actual, expected,
                    "destination={destination} right={right} memory={memory}"
                );
            }
        }
    }
}

#[test]
fn blend_memory_commit_is_exact() {
    let bytes = encoding(Some(0x66), 0x3814, 3, 3, true, false);
    let mut fixture = Fixture::new(CAPACITY);
    let artifact = Fixture::artifact(PC, &bytes, target());
    let input = vector(9, 0x53);
    fixture.write_bytes(SLOT as usize, &input);
    fixture.trap_memory_commit_points(&artifact, FrameCompare::Exact, |fixture| {
        let mut before = state(fixture);
        before.q[0].fill(0x80);
        let after = select_expected(&before, 3, input, Width::Word);
        (before, after)
    });
}

fn test_expected(before: &Frame, zf: bool, cf: bool) -> Frame {
    let mut after = finish(before, 5);
    after.flags = (before.flags & !0x8d5) | u64::from(cf) | (u64::from(zf) << 6);
    after.deferred = [0; 4];
    after
}

#[test]
fn ptest_covers_all_zf_cf_combinations_and_clears_deferred_flags() {
    let cases = [
        ([0; 16], [0; 16], true, true),
        ([0; 16], [0xff; 16], true, false),
        ([0xff; 16], [0; 16], true, true),
        ([0xff; 16], [0xff; 16], false, true),
    ];
    for (left, right, zf, cf) in cases {
        for memory in [false, true] {
            let mut fixture = Fixture::new(CAPACITY);
            let bytes = encoding(
                Some(0x66),
                0x3817,
                3,
                if memory { 3 } else { 7 },
                memory,
                false,
            );
            let code = fixture.code(PC, &bytes);
            fixture.write_bytes(SLOT as usize, &right);
            let mut before = state(&fixture);
            before.q[3] = left;
            before.q[7] = right;
            before.deferred = [
                0,
                1,
                u64::from(u32::MAX),
                crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
            ];
            let expected = test_expected(&before, zf, cf);
            let mut actual = before;
            assert_eq!(
                fixture.execute(&code, &mut actual),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(actual, expected, "zf={zf} cf={cf} memory={memory}");
        }
    }

    let mut fixture = Fixture::new(CAPACITY);
    let bytes = encoding(Some(0x66), 0x3817, 3, 7, false, false);
    let code = fixture.code(PC, &bytes);
    let mut left = [0_u8; 16];
    let mut right = [0_u8; 16];
    left[0] = 1;
    right[0] = 1;
    right[1] = 1;
    let mut before = state(&fixture);
    before.q[3] = left;
    before.q[7] = right;
    let expected = test_expected(&before, false, false);
    let mut actual = before;
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(actual, expected);
    drop(fixture);

    // 覆盖 PTEST 寄存器/内存与 256 位 VPTEST 带有活跃延迟标志时的每个原生字双状态提交。
    for (simd, memory) in [
        (&[0x66, 0x0f, 0x38, 0x17, 0xdf][..], false),
        (&[0x66, 0x0f, 0x38, 0x17, 0x1b][..], true),
        (&[0xc4, 0xe2, 0x7d, 0x17, 0xdf][..], false),
    ] {
        let mut program = vec![0x83, 0xe8, 1]; // sub eax, 1（在 x19–x22 留下活跃延迟记录）
        program.extend_from_slice(simd);
        Fixture::every_word_resumes(CAPACITY, PC, 0x10000, &program, |fixture, frame| {
            frame.gpr[3] = SLOT;
            frame.q[3] = left;
            frame.q[7] = right;
            frame.q[19] = [0; 16];
            frame.q[23] = [0xff; 16];
            if memory {
                fixture.write_bytes(SLOT as usize, &right);
            }
        });
    }
}

fn widened(source: [u8; 16], from: Width, to: Width, signed: bool) -> [u8; 16] {
    let from_bytes = usize::from(from.bits() / 8);
    let to_bytes = usize::from(to.bits() / 8);
    let mut result = [0; 16];
    for lane in 0..16 / to_bytes {
        let mut value = [0; 8];
        value[..from_bytes].copy_from_slice(&source[lane * from_bytes..(lane + 1) * from_bytes]);
        let raw = u64::from_le_bytes(value);
        let value = if signed {
            let shift = 64 - from.bits();
            (((raw << shift) as i64) >> shift) as u64
        } else {
            raw
        };
        result[lane * to_bytes..(lane + 1) * to_bytes]
            .copy_from_slice(&value.to_le_bytes()[..to_bytes]);
    }
    result
}

fn widening_cases() -> [(u16, Width, Width, bool); 12] {
    [
        (0x3820, Width::Byte, Width::Half, true),
        (0x3821, Width::Byte, Width::Word, true),
        (0x3822, Width::Byte, Width::Double, true),
        (0x3823, Width::Half, Width::Word, true),
        (0x3824, Width::Half, Width::Double, true),
        (0x3825, Width::Word, Width::Double, true),
        (0x3830, Width::Byte, Width::Half, false),
        (0x3831, Width::Byte, Width::Word, false),
        (0x3832, Width::Byte, Width::Double, false),
        (0x3833, Width::Half, Width::Word, false),
        (0x3834, Width::Half, Width::Double, false),
        (0x3835, Width::Word, Width::Double, false),
    ]
}

#[test]
fn widening_sign_zero_and_page_end_memory_width_are_exact() {
    let input = [
        0x80, 0xff, 0x7f, 1, 0x81, 2, 0x80, 3, 4, 5, 6, 7, 8, 9, 10, 11,
    ];
    for (opcode, from, to, signed) in widening_cases() {
        for memory in [false, true] {
            let mut fixture = Fixture::new(CAPACITY);
            let bytes = encoding(
                Some(0x66),
                opcode,
                3,
                if memory { 3 } else { 7 },
                memory,
                false,
            );
            let code = fixture.code(PC, &bytes);
            fixture.write_bytes(SLOT as usize, &input);
            let mut before = state(&fixture);
            before.q[7] = input;
            let mut expected = finish(&before, bytes.len());
            expected.q[3] = widened(input, from, to, signed);
            let mut actual = before;
            assert_eq!(
                fixture.execute(&code, &mut actual),
                Stop::Boundary(ExitKind::Fallthrough),
                "opcode={opcode:#x} memory={memory}"
            );
            assert_eq!(actual, expected);
        }

        let mut fixture = Fixture::new(CAPACITY);
        let bytes = encoding(Some(0x66), opcode, 3, 3, true, false);
        let code = fixture.code(PC, &bytes);
        let count = usize::from(16 * u16::from(from.bits()) / u16::from(to.bits()));
        let page = fixture.memory.page_size();
        let guard_page = 0x8000usize;
        let slot = guard_page - count;
        fixture.write_bytes(slot, &input[..count]);
        fixture
            .memory
            .protect(guard_page, page, libc::PROT_NONE)
            .unwrap();
        let mut before = state(&fixture);
        before.gpr[3] = slot as u64;
        let mut expected = finish(&before, bytes.len());
        expected.q[3] = widened(input, from, to, signed);
        let mut actual = before;
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough),
            "page-end opcode={opcode:#x} bytes={count}"
        );
        assert_eq!(actual, expected);
    }
}

#[test]
fn every_align_and_blend_immediate_control_matches_the_independent_model() {
    for control in 0..=u8::MAX {
        for align in [false, true] {
            let mut fixture = Fixture::new(CAPACITY);
            let mut bytes = encoding(
                Some(0x66),
                if align { 0x3a0f } else { 0x3a0e },
                3,
                7,
                false,
                false,
            );
            bytes.push(control);
            let code = fixture.code(PC, &bytes);
            let mut before = state(&fixture);
            before.q[3] = core::array::from_fn(|index| index as u8);
            before.q[7] = core::array::from_fn(|index| 0x80 + index as u8);
            let (left, right) = (before.q[3], before.q[7]);
            let mut expected = finish(&before, bytes.len());
            expected.q[3] = if align {
                core::array::from_fn(|index| {
                    let source = usize::from(control) + index;
                    if source >= 32 {
                        0
                    } else if source < 16 {
                        right[source]
                    } else {
                        left[source - 16]
                    }
                })
            } else {
                core::array::from_fn(|index| {
                    if control & (1 << (index / 2)) == 0 {
                        left[index]
                    } else {
                        right[index]
                    }
                })
            };
            let mut actual = before;
            assert_eq!(
                fixture.execute(&code, &mut actual),
                Stop::Boundary(ExitKind::Fallthrough),
                "align={align} control={control:#04x}"
            );
            assert_eq!(actual, expected, "align={align} control={control:#04x}");
        }
    }
}
