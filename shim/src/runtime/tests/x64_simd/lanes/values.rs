use super::*;

#[test]
fn masks_cover_every_sign_combination_with_unrelated_low_bits_and_all_registers() {
    let mut fixture = Fixture::new(CAPACITY);
    for bits in [8, 32, 64] {
        let case = Case::Mask {
            bits,
            destination: 0,
            source: 3,
        };
        let code = fixture.code(PC, &case.bytes());
        for mask in 0..1u32 << (128 / bits) {
            let mut before = state(&fixture);
            for (index, lane) in before.q[3]
                .chunks_exact_mut(usize::from(bits / 8))
                .enumerate()
            {
                for (byte, value) in lane.iter_mut().enumerate() {
                    *value = mask
                        .wrapping_mul(19)
                        .wrapping_add((index * 7 + byte * 23) as u32)
                        as u8;
                }
                let last = lane.last_mut().unwrap();
                *last = (*last & 127) | (((mask >> index) & 1) as u8 * 128);
            }
            let mut expected = finish(&before, case.bytes().len());
            expected.gpr[0] = u64::from(mask);
            let mut actual = before;
            assert_eq!(
                fixture.execute(&code, &mut actual),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(actual, expected, "bits={bits} mask={mask:#x}");
        }
        for destination in 0..16 {
            for source in 0..16 {
                let case = Case::Mask {
                    bits,
                    destination,
                    source,
                };
                let code = fixture.code(PC, &case.bytes());
                let before = state(&fixture);
                let expected = case.apply(&before, [0; 16]);
                let mut actual = before;
                assert_eq!(
                    fixture.execute(&code, &mut actual),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
                assert_eq!(actual, expected, "{case:?}");
            }
        }
    }
}

#[test]
fn every_shuffle_control_covers_aliases_high_registers_and_actual_memory() {
    let mut fixture = Fixture::new(CAPACITY);
    let input = vector(8, 0x37);
    fixture.write_bytes(SLOT as usize, &input);
    let memory = fixture.bytes();
    for group in [Group::Dwords, Group::LowWords, Group::HighWords] {
        for (destination, source) in [
            (0, Input::Register(0)),
            (0, Input::Register(1)),
            (15, Input::Register(15)),
            (15, Input::Register(8)),
            (2, Input::Memory),
        ] {
            for control in 0..=255 {
                let case = Case::Shuffle {
                    group,
                    control,
                    destination,
                    source,
                };
                let code = fixture.code(PC, &case.bytes());
                let before = state(&fixture);
                let expected = case.apply(&before, input);
                let mut actual = before;
                assert_eq!(
                    fixture.execute(&code, &mut actual),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
                assert_eq!(actual, expected, "{case:?}");
            }
        }
    }
    assert_eq!(fixture.bytes(), memory);
}

#[test]
fn compare_and_mask_execute_a_page_bounded_zero_byte_search_in_one_region() {
    // MOVDQU xmm0,[rbx]; PXOR xmm1,xmm1; PCMPEQB xmm0,xmm1; PMOVMSKB eax,xmm0.
    let bytes = [
        0xf3, 0x0f, 0x6f, 0x03, 0x66, 0x0f, 0xef, 0xc9, 0x66, 0x0f, 0x74, 0xc1, 0x66, 0x0f, 0xd7,
        0xc0,
    ];
    let mut fixture = Fixture::new(CAPACITY);
    let code = fixture.code(PC, &bytes);
    for zero in 0..=16 {
        let mut input = [0x7f; 16];
        if zero < 16 {
            input[zero] = 0;
        }
        fixture.write_bytes(SLOT as usize, &input);
        let mut actual = state(&fixture);
        let mut expected = finish(&actual, bytes.len());
        expected.q[0] = core::array::from_fn(|index| if index == zero { 255 } else { 0 });
        expected.q[1] = [0; 16];
        expected.gpr[0] = if zero < 16 { 1 << zero } else { 0 };
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(actual, expected);
    }
}
