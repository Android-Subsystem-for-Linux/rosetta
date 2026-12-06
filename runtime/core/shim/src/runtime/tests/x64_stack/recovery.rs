//! 每个可达发射词的精确恢复；栈内存和寄存器只能在同一提交点可见。
use super::*;

#[test]
fn every_reachable_stack_word_recovers_one_complete_instruction_boundary() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    let mut unreached = 0;
    for case in [
        Case::push_register(8, 4),
        Case::push_memory(8),
        Case::pop_register(8, 5),
        Case::pop_memory(8),
        Case::leave(8),
        Case::push_memory(2),
        Case::pop_memory(2),
        Case::leave(2),
    ] {
        let artifact = Fixture::artifact(PC, &case.bytes, Fixture::x64_target(false));
        for offset in (0..artifact.code().len()).step_by(4) {
            let (before, mut memory) = prepare(&mut fixture, &case, DATA);
            let (after, after_memory) = case.expected(&before, &memory);
            let code = fixture.publish(artifact.with_trap(offset));
            let mut state = before.clone();
            match fixture.execute(&code, &mut state) {
                Stop::Fault(fault) => {
                    assert_eq!(
                        fault.signal(),
                        libc::SIGTRAP,
                        "{} offset={offset}",
                        case.name
                    );
                    check_recovered(
                        &fixture,
                        &before,
                        &after,
                        &after_memory,
                        &state,
                        &mut memory,
                    );
                    captured += 1;
                }
                Stop::Boundary(ExitKind::Fallthrough) => unreached += 1,
                other => panic!("{} offset={offset}: {other:?}", case.name),
            }
        }
    }
    assert!(captured > 0);
    eprintln!("x64 stack BRK captured={captured}; unreachable_not_passed={unreached}");
}
