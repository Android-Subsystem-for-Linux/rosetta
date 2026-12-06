//! 三种 DIT 访问形式及完整正常边界，所有 Rt 都包含保护寄存器与 XZR。

use super::*;

#[test]
#[ignore = "requires FEAT_DIT execution environment"]
fn normal_dit_boundaries_keep_full_guest_state() {
    require_dit();
    let _restore = host::RestoreDit::capture();
    let mut arena = Arena::new(1 << 20).unwrap();
    let mut thread = ExecutionThread::new().unwrap();
    for opaque in OPAQUE {
        for initial in [false, true] {
            for case in Case::all() {
                let mut state = input(initial, opaque);
                let expected = case.after(&state);
                let name = format!("normal-{}-{initial}-{opaque:016x}", case.name);
                let code = publish(&mut arena, &name, &case.words(&state));
                assert_eq!(
                    unsafe { thread.run(&code, &mut state, 0) }.unwrap(),
                    Stop::Boundary(case.kind),
                    "{name}"
                );
                assert_frame(&state, &expected);
                assert_eq!(state.window_base, 0);
            }
        }
    }
}

#[test]
#[ignore = "requires FEAT_DIT execution environment"]
fn immediate_imm4_and_all_register_forms_observe_real_dit() {
    require_dit();
    let _restore = host::RestoreDit::capture();
    let mut arena = Arena::new(1 << 20).unwrap();
    let mut thread = ExecutionThread::new().unwrap();
    for initial in [false, true] {
        for immediate in 0..16 {
            let mut state = input(initial, OPAQUE[0]);
            let mut expected = state.clone();
            expected.flags = (expected.flags & !DIT) | (u64::from(immediate & 1) << 24);
            expected.pc = PC + 4;
            let name = format!("imm4-{initial}-{immediate}");
            let code = publish(&mut arena, &name, &[msr_immediate(immediate)]);
            assert_eq!(
                unsafe { thread.run(&code, &mut state, 0) }.unwrap(),
                Stop::Boundary(ExitKind::Fallthrough),
                "{name}"
            );
            assert_frame(&state, &expected);
        }
        for register in 0..32u32 {
            for read in [false, true] {
                for value in [false, true] {
                    let mut state = input(initial, OPAQUE[1]);
                    if register < 31 && !read {
                        // 其余位非均匀且非零，只有 bit24 能影响 DIT。
                        state.gpr[register as usize] =
                            (0x8d34_67fa_a0c5_0291 & !DIT) | if value { DIT } else { 0 };
                    }
                    let mut expected = state.clone();
                    expected.pc = PC + 4;
                    let word = if read {
                        if register < 31 {
                            expected.gpr[register as usize] = state.flags & DIT;
                        }
                        0xd53b_42a0 | register
                    } else {
                        let written = value && register < 31;
                        expected.flags = (expected.flags & !DIT) | if written { DIT } else { 0 };
                        0xd51b_42a0 | register
                    };
                    let name = format!("register-{initial}-{register}-read{read}-value{value}");
                    let code = publish(&mut arena, &name, &[word]);
                    assert_eq!(
                        unsafe { thread.run(&code, &mut state, 0) }.unwrap(),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{name}"
                    );
                    assert_frame(&state, &expected);
                }
            }
        }
    }
}
