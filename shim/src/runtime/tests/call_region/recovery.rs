//! BRK 只选新增 LR/RET 阶段；预期是原程序的完整架构状态，不回读产物布局生成答案。
use super::*;
use crate::recovery::{Location, Pc};

fn states(before: &Frame, multiple: bool, choice: u64) -> Vec<Frame> {
    let pc = before.pc;
    let mut original = before.clone();
    let mut result = vec![original.clone()];
    original.pc = pc + 4;
    result.push(original.clone());
    original.gpr[0] = 0;
    original.pc = pc + 8;
    result.push(original.clone());
    if multiple {
        original.pc = pc + if choice == 0 { 12 } else { 20 };
        result.push(original.clone());
    }
    original.gpr[30] = pc
        + if multiple {
            if choice == 0 { 16 } else { 24 }
        } else {
            12
        };
    original.pc = pc;
    result.push(original.clone());
    original.pc = pc + if multiple { 32 } else { 16 };
    result.push(original.clone());
    original.pc = original.gpr[30];
    result.push(original.clone());
    result
}

#[test]
fn every_reachable_lr_materialization_and_return_guard_word_recovers_a_complete_stage() {
    let pc = 0x1234_5678_9abc_0000;
    let mut arena = Arena::new(4 << 20).unwrap();
    let mut thread = ExecutionThread::new().unwrap();
    let mut captured = 0;
    let mut unreached = 0;
    for multiple in [false, true] {
        let artifact = region(pc, &program(multiple, 30, false));
        for choice in [0, 1] {
            let mut before = initial(pc, 0xa000_1000);
            before.gpr[1] = choice;
            let expected = states(&before, multiple, choice);
            for point in artifact.state_points() {
                let lr = artifact.layouts()[point.layout as usize]
                    .bindings
                    .iter()
                    .any(|binding| {
                        binding.register == crate::ir::Register::Gpr(30)
                            && matches!(binding.location, Location::Constant(_))
                    });
                let ret = point.pc == Pc::Guest(pc + if multiple { 32 } else { 16 });
                if !lr && !ret && point.pc != Pc::Target {
                    continue;
                }
                for offset in (point.start as usize..point.end as usize).step_by(4) {
                    let code = publish(&mut arena, artifact.with_trap(offset));
                    let mut state = before.clone();
                    match unsafe { thread.run(&code, &mut state, 0) }.unwrap() {
                        Stop::Fault(fault) => {
                            assert_eq!(fault.signal(), libc::SIGTRAP);
                            assert!(
                                expected.contains(&state),
                                "multiple={multiple} choice={choice} offset={offset:#x} state={state:#?}"
                            );
                            captured += 1;
                        }
                        Stop::Boundary(ExitKind::Syscall) => unreached += 1,
                        other => panic!("offset={offset:#x} {other:?}"),
                    }
                }
            }
        }
    }
    assert!(captured >= 32);
    eprintln!("call-region new-stage BRK captured={captured}; unreachable_not_passed={unreached}");
}
