use super::*;

#[test]
fn a64_sp_memory_alignment_matches_native_without_changing_flags_or_storing_on_fault() {
    #[repr(align(32))]
    struct Memory([u8; 128]);
    for word in [0xf940_03e0u32, 0xf900_03e0, 0xf940_07e0] {
        let code = executable(Isa::A64, &word.to_le_bytes());
        let mut thread = ExecutionThread::new().unwrap();
        for offset in 0..16 {
            let mut memory = Memory([0x5a; 128]);
            let mut state = frame(Isa::A64);
            state.sp = offset;
            state.flags = 0x9000_0000;
            let before = state.clone();
            let stop =
                unsafe { thread.run(&code, &mut state, memory.0.as_mut_ptr() as u64) }.unwrap();
            assert_eq!(state.flags, before.flags);
            assert_eq!(state.sp, before.sp);
            assert_eq!(state.q, before.q);
            assert_eq!(state.tls, before.tls);
            if offset == 0 {
                assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
                assert_eq!(state.pc, 0x1004);
                if word == 0xf900_03e0 {
                    assert_eq!(&memory.0[..8], &before.gpr[0].to_le_bytes());
                } else {
                    assert_eq!(state.gpr[0], 0x5a5a_5a5a_5a5a_5a5a);
                }
            } else {
                let Stop::Fault(fault) = stop else {
                    panic!("unaligned SP must fault before access")
                };
                assert_eq!(fault.signal(), libc::SIGBUS);
                assert_eq!(fault.code(), libc::BUS_ADRALN);
                assert_eq!(fault.address(), offset);
                // The hardware SP (window base + SP) takes the real SP alignment fault.
                assert!(fault.native_pc.is_some());
                assert_eq!(state.pc, 0x1000);
                assert_eq!(state.gpr, before.gpr);
                assert_eq!(memory.0, [0x5a; 128]);
            }
        }
    }
}

#[test]
fn a64_sp_alignment_proof_rechecks_writes_and_branch_entries() {
    for (words, sp, x0, x1, expected_pc, expected_sp) in [
        (
            vec![0xf940_03e0, 0x9100_003f, 0xf900_03e2],
            0,
            0,
            8,
            0x1008,
            8,
        ),
        (
            vec![0xb500_0040, 0xf940_03e2, 0xf900_03e1],
            8,
            1,
            0x1234,
            0x1008,
            8,
        ),
        (
            vec![0xf940_03e0, 0x9100_07ff, 0xf900_03e2],
            0,
            0,
            0,
            0x1008,
            1,
        ),
        (
            vec![0xf940_03e0, 0x8b30_63ff, 0xf900_03e2],
            0,
            0,
            0,
            0x1008,
            1,
        ),
    ] {
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let code = executable(Isa::A64, &bytes);
        let mut memory = Bytes([0x5au8; 128]);
        let mut state = frame(Isa::A64);
        state.sp = sp;
        state.gpr[0] = x0;
        state.gpr[1] = x1;
        state.gpr[16] = 1;
        state.flags = 0xa000_0000;
        let stop = unsafe {
            ExecutionThread::new()
                .unwrap()
                .run(&code, &mut state, memory.as_mut_ptr() as u64)
        }
        .unwrap();
        let Stop::Fault(fault) = stop else {
            panic!("expected SP alignment fault")
        };
        assert_eq!(fault.signal(), libc::SIGBUS);
        assert_eq!(fault.address(), expected_sp);
        assert_eq!(state.pc, expected_pc);
        assert_eq!(state.sp, expected_sp);
        assert_eq!(state.flags, 0xa000_0000);
        assert_eq!(&*memory, &[0x5a; 128]);
    }
    // 对齐只约束语义上的 SP。普通 GPR=8 以及暂时不齐后恢复 SP 都合法。
    for (words, sp, final_sp) in [
        (vec![0xf940_0020], 8, 8),
        (vec![0x9100_07ff, 0xd100_07ff, 0xf940_03e0], 0, 0),
        (vec![0xf940_03e0, 0x9100_43ff, 0xf940_03e2], 0, 16),
        (vec![0xf940_03e0, 0x1100_43ff, 0xf940_03e2], 0, 16),
    ] {
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let code = executable(Isa::A64, &bytes);
        let mut memory = Bytes([0x5au8; 128]);
        let mut state = frame(Isa::A64);
        state.sp = sp;
        state.gpr[1] = 8;
        assert_eq!(
            unsafe { run(&code, &mut state, memory.as_mut_ptr() as u64) }.unwrap(),
            ExitKind::Fallthrough
        );
        assert_eq!(state.gpr[0], 0x5a5a_5a5a_5a5a_5a5a);
        assert_eq!(state.sp, final_sp);
    }
}
