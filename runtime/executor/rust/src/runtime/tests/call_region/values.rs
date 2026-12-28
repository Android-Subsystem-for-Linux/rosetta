use super::*;
use crate::runtime::memory::Reservation;

#[test]
fn actual_lr_and_every_nzcv_survive_single_and_shared_return_guards() {
    let mut thread = ExecutionThread::new().unwrap();
    let mut arena = Arena::new(1 << 20).unwrap();
    let pc = 0x1234_5678_9abc_0000;
    for multiple in [false, true] {
        let code = publish(&mut arena, region(pc, &program(multiple, 30, false)));
        for choice in [0, 1] {
            for nzcv in 0..16u64 {
                let mut state = initial(pc, (nzcv << 28) | 0x1000);
                state.gpr[1] = choice;
                let mut expected = state.clone();
                expected.gpr[0] = 0;
                expected.gpr[30] = pc
                    + if multiple {
                        if choice == 0 { 16 } else { 24 }
                    } else {
                        12
                    };
                if multiple && choice != 0 {
                    expected.gpr[2] += 7;
                }
                expected.pc = pc + if multiple { 40 } else { 16 };
                expected.exit = ExitKind::Syscall.encode(4);
                assert_eq!(
                    unsafe { thread.run(&code, &mut state, 0) }.unwrap(),
                    Stop::Boundary(ExitKind::Syscall)
                );
                assert_eq!(
                    state, expected,
                    "multiple={multiple} choice={choice} nzcv={nzcv}"
                );
            }
        }
    }
}

#[test]
fn ret_uses_its_real_reserved_or_modified_target_and_compares_all_64_bits() {
    let mut thread = ExecutionThread::new().unwrap();
    let mut arena = Arena::new(1 << 20).unwrap();
    let pc = 0x1234_5678_9abc_0000;
    for register in [19, 16, 17, 18, 27, 28] {
        for multiple in [false, true] {
            let code = publish(&mut arena, region(pc, &program(multiple, register, false)));
            let continuation = pc + if multiple { 24 } else { 12 };
            for altered in [false, true] {
                let actual = if altered {
                    continuation ^ (1 << 40)
                } else {
                    continuation
                };
                let mut state = initial(pc, 0xb000_1000);
                state.gpr[register as usize] = actual;
                let mut expected = state.clone();
                expected.gpr[0] = 0;
                expected.gpr[30] = pc + if multiple { 16 } else { 12 };
                let kind = if altered {
                    ExitKind::Return
                } else {
                    ExitKind::Syscall
                };
                expected.pc = if altered {
                    actual
                } else {
                    pc + if multiple { 40 } else { 16 }
                };
                if multiple && !altered {
                    expected.gpr[2] += 7;
                }
                expected.exit = kind.encode(4);
                assert_eq!(
                    unsafe { thread.run(&code, &mut state, 0) }.unwrap(),
                    Stop::Boundary(kind)
                );
                assert_eq!(
                    state, expected,
                    "Rt={register} multiple={multiple} altered={altered}"
                );
            }
        }
    }
}

#[test]
fn a_real_stack_write_changes_lr_without_a_private_return_prediction() {
    let page = rustix::param::page_size();
    let mut window = Reservation::new(page).unwrap();
    window
        .protect(0, page, libc::PROT_READ | libc::PROT_WRITE)
        .unwrap();
    let mut arena = Arena::new(65536).unwrap();
    let pc = 0x1234_5678_9abc_0000;
    let code = publish(&mut arena, region(pc, &program(false, 30, true)));
    let mut thread = ExecutionThread::new().unwrap();
    for modified in [false, true] {
        let actual = (pc + 12) ^ if modified { 1 << 40 } else { 0 };
        unsafe {
            ((window.base() + 256) as *mut u64).write(actual);
        }
        let mut state = initial(pc, 0x6000_1000);
        state.sp = 256;
        let mut expected = state.clone();
        expected.gpr[0] = 0;
        expected.gpr[30] = actual;
        expected.window_base = window.base();
        let kind = if modified {
            ExitKind::Return
        } else {
            ExitKind::Syscall
        };
        expected.pc = if modified { actual } else { pc + 16 };
        expected.exit = kind.encode(4);
        assert_eq!(
            unsafe { thread.run(&code, &mut state, window.base()) }.unwrap(),
            Stop::Boundary(kind)
        );
        assert_eq!(state, expected);
        assert_eq!(
            unsafe { ((window.base() + 256) as *const u64).read() },
            actual
        );
    }
}
