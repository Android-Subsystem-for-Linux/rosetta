use super::*;

#[test]
fn x86_segments_and_cpuid_contract() {
    let mut fixture = Fixture::new(CAPACITY);

    // mov eax, gs; push fs; mov gs, bx (pre-commit: pc stays at mov gs,bx; GS selector unchanged)
    let code = x86_code(&mut fixture, PC, &[0x8c, 0xe8, 0x0f, 0xa0, 0x8e, 0xeb]);
    let mut state = x86_state(&fixture, PC, STACK);
    state.seg_selectors[asl_abi_shim::EXECUTION_SEG_FS as usize] = 0x0033;
    state.seg_selectors[asl_abi_shim::EXECUTION_SEG_GS as usize] = 0x0063;
    state.gpr[3] = 0x1234_0073;
    let stop = fixture.execute(&code, &mut state);
    assert_eq!(
        stop,
        Stop::Boundary(ExitKind::X86SegmentLoad {
            segment: asl_abi_shim::EXECUTION_SEG_GS,
            selector: 0x0073,
            length: 2,
            pop_bytes: 0,
        })
    );
    assert_eq!(state.pc, PC + 4);
    assert_eq!(state.gpr[0], 0x0063);
    assert_eq!(state.gpr[4], STACK - 4);
    assert_eq!(read_u32(&fixture, STACK - 4), 0x0033);
    assert_eq!(
        state.seg_selectors[asl_abi_shim::EXECUTION_SEG_GS as usize],
        0x0063
    );

    // pop fs (pre-commit: pc, ESP, and FS selector all remain pre-instruction)
    write_u32(&mut fixture, STACK - 4, 0x005b);
    let code = x86_code(&mut fixture, PC, &[0x0f, 0xa1]);
    let mut state = x86_state(&fixture, PC, STACK - 4);
    state.seg_selectors[asl_abi_shim::EXECUTION_SEG_FS as usize] = 0x0053;
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::X86SegmentLoad {
            segment: asl_abi_shim::EXECUTION_SEG_FS,
            selector: 0x005b,
            length: 2,
            pop_bytes: 4,
        })
    );
    assert_eq!(state.pc, PC);
    assert_eq!(state.gpr[4], STACK - 4);
    assert_eq!(
        state.seg_selectors[asl_abi_shim::EXECUTION_SEG_FS as usize],
        0x0053
    );

    // CPUID leaf 1 (no SEP bit 11), 0x80000001 (no SYSCALL/LM), 0x80000008 (32/32)
    let code = x86_code(&mut fixture, PC, &[0x0f, 0xa2]);
    for (leaf, check_gpr, mask, expected) in [
        (1u64, 2usize, 1u64 << 11, 0u64),
        (0x8000_0001, 2, (1 << 11) | (1 << 29), 0),
        (0x8000_0008, 0, u64::MAX, 0x2020),
    ] {
        let mut state = x86_state(&fixture, PC, STACK);
        state.gpr[0] = leaf;
        assert_eq!(
            fixture.execute(&code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state.gpr[check_gpr] & mask, expected);
    }
}

#[test]
fn x86_ss_segment_load_preserves_fault_state_for_all_encodings() {
    let mut fixture = Fixture::new(CAPACITY);

    // mov ss,[esp] (8e 14 24), mov ss,[esp+0x17] (8e 54 24 17), pop ss (17), data16 pop ss (66 17)
    // all exit pre-commit with exact instruction length & pop_bytes while leaving pc/ESP/SS intact.
    write_u32(&mut fixture, STACK - 0x20, 0x0000);
    write_u32(&mut fixture, STACK - 0x20 + 0x17, 0x0023);
    for (bytes, want_sel, want_len, want_pop) in [
        (&[0x8e, 0x14, 0x24][..], 0x0000u16, 3u8, 0u8),
        (&[0x8e, 0x54, 0x24, 0x17][..], 0x0023u16, 4u8, 0u8),
        (&[0x17][..], 0x0000u16, 1u8, 4u8),
        (&[0x66, 0x17][..], 0x0000u16, 2u8, 2u8),
    ] {
        let code = x86_code(&mut fixture, PC, bytes);
        let mut state = x86_state(&fixture, PC, STACK - 0x20);
        state.seg_selectors[asl_abi_shim::EXECUTION_SEG_SS as usize] = 0x002b;
        assert_eq!(
            fixture.execute(&code, &mut state),
            Stop::Boundary(ExitKind::X86SegmentLoad {
                segment: asl_abi_shim::EXECUTION_SEG_SS,
                selector: want_sel,
                length: want_len,
                pop_bytes: want_pop,
            }),
            "bytes={bytes:02x?}"
        );
        assert_eq!(state.pc, PC, "bytes={bytes:02x?}");
        assert_eq!(state.gpr[4], STACK - 0x20, "bytes={bytes:02x?}");
        assert_eq!(
            state.seg_selectors[asl_abi_shim::EXECUTION_SEG_SS as usize],
            0x002b,
            "bytes={bytes:02x?}"
        );
    }

    // ExitKind::decode rejects invalid pop_bytes or non-zero upper bits on X86SegmentLoad.
    let valid_exit = ExitKind::X86SegmentLoad {
        segment: asl_abi_shim::EXECUTION_SEG_SS,
        selector: 0x0023,
        length: 2,
        pop_bytes: 2,
    }
    .encode(2);
    assert!(ExitKind::decode(valid_exit).is_ok());
    assert!(ExitKind::decode(valid_exit | (1u64 << 48)).is_err());
    let bad_pop = (valid_exit & !(0xffu64 << 40)) | (3u64 << 40);
    assert!(ExitKind::decode(bad_pop).is_err());
}
