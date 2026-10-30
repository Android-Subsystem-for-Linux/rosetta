use super::*;

#[test]
fn always_taken_branches_skip_dead_exclusive_instructions_in_one_entry() {
    for branch in [0x5400_006e, 0x5400_006f, 0xb400_007f, 0x3600_007f] {
        let code = region(0x1000, &[branch, 0xc85f_7c02, 0xc803_7c02, 0xd400_0001]);
        assert_eq!(code.artifact().source().byte_len(), 8);
        let mut state = frame(Isa::A64);
        state.pc = 0x1000;
        state.flags = 0x95c3_6a91;
        let mut expected = state.clone();
        expected.pc = 0x1010;
        expected.exit = ExitKind::Syscall.encode(4);
        assert_eq!(
            unsafe { run(&code, &mut state, 0) }.unwrap(),
            ExitKind::Syscall
        );
        assert_eq!(state, expected, "constant branch {branch:08x}");
    }
}

#[test]
fn forward_test_backward_body_stays_native_and_matches_complete_state() {
    let mut thread = ExecutionThread::new().unwrap();
    for counter in [0, 16, 17, 18, 27, 28, 30] {
        for accumulator in [2, 16, 17, 18, 27, 28, 30] {
            if counter == accumulator {
                continue;
            }
            let code = region(
                0x1000,
                &[
                    0x1400_0004, // B test at +16.
                    0x9100_0c00 | accumulator << 5 | accumulator,
                    0x1400_0002, // B test; +12 is real data.
                    0xffff_ffff,
                    0xf100_0400 | counter << 5 | counter,
                    0x54ff_ff81, // B.NE body at +4.
                    0xd400_0001,
                ],
            );
            assert_eq!(code.artifact().source().byte_len(), 24);
            assert_eq!(code.artifact().source().segments().len(), 2);
            for count in [1, 2, 257] {
                let mut state = frame(Isa::A64);
                state.pc = 0x1000;
                state.flags = 0x95c3_6a91;
                state.fpcr = 0x0040_0000;
                state.fpsr = 0x0800_0001;
                state.gpr[counter as usize] = count;
                let mut remaining = count;
                let mut sum = state.gpr[accumulator as usize];
                let nzcv: u64;
                unsafe {
                    core::arch::asm!(
                        "b 3f", "2:", "add {sum}, {sum}, #3",
                        "3:", "subs {remaining}, {remaining}, #1", "b.ne 2b",
                        "mrs {nzcv}, nzcv",
                        remaining = inout(reg) remaining,
                        sum = inout(reg) sum,
                        nzcv = out(reg) nzcv,
                        options(nomem, nostack)
                    );
                }
                let mut expected = state.clone();
                expected.gpr[counter as usize] = remaining;
                expected.gpr[accumulator as usize] = sum;
                expected.flags = (expected.flags & !Frame::NZCV_MASK) | nzcv;
                expected.pc = 0x101c;
                expected.exit = ExitKind::Syscall.encode(4);
                assert_eq!(
                    unsafe { thread.run(&code, &mut state, 0) }.unwrap(),
                    Stop::Boundary(ExitKind::Syscall),
                    "an internal branch must not return to Rust"
                );
                assert_eq!(state, expected, "counter x{counter}, sum x{accumulator}");
            }
        }
    }
}

#[test]
fn earlier_target_keeps_actual_entry_and_future_unsupported_is_only_taken() {
    let code = region(0x1010, &[0x9100_0c42, 0xd400_0001, 0, 0, 0x17ff_fffc]);
    assert_eq!(code.artifact().entry(), 0x1010);
    assert_eq!(code.artifact().source().start(), 0x1000);
    let mut state = frame(Isa::A64);
    state.pc = 0x1010;
    let mut expected = state.clone();
    expected.gpr[2] += 3;
    expected.pc = 0x1008;
    expected.exit = ExitKind::Syscall.encode(4);
    assert_eq!(
        unsafe { run(&code, &mut state, 0) }.unwrap(),
        ExitKind::Syscall
    );
    assert_eq!(state, expected);

    // CBNZ x0,target; ADD x2,#3; SVC; literal; unsupported CLZ.
    let code = region(
        0x1000,
        &[
            0xb500_0080,
            0x9100_0c42,
            0xd400_0001,
            0xffff_ffff,
            0xdac1_0230,
        ],
    );
    for taken in [false, true] {
        let mut state = frame(Isa::A64);
        state.pc = 0x1000;
        state.gpr[0] = u64::from(taken);
        let mut expected = state.clone();
        let stop = unsafe { ExecutionThread::new().unwrap().run(&code, &mut state, 0) }.unwrap();
        if taken {
            expected.pc = 0x1010;
            assert!(matches!(stop, Stop::Fault(fault) if fault.signal() == libc::SIGILL));
            expected.exit = state.exit;
        } else {
            expected.gpr[2] += 3;
            expected.pc = 0x100c;
            expected.exit = ExitKind::Syscall.encode(4);
            assert!(matches!(stop, Stop::Boundary(ExitKind::Syscall)));
        }
        assert_eq!(state, expected, "future unsupported taken={taken}");
    }
}
