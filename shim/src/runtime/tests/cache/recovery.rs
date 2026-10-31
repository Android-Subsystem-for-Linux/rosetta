//! 对实际 cache 指令及冷通知出口的每个可达 native 词插入真实 BRK。
use super::*;
use crate::recovery::Pc;

#[test]
fn every_reachable_isb_step_recovers_the_uncommitted_guest_instruction() {
    native::require_support();
    let window = window();
    initialize(&window);
    let mut arena = Arena::new(1 << 20).unwrap();
    let mut thread = ExecutionThread::new().unwrap();
    let mut captured = 0;
    let exit = ExitKind::InstructionSync;
    let code = executable(Isa::A64, &0xd503_3fdfu32.to_le_bytes());
    let committed = code
        .artifact()
        .state_points()
        .iter()
        .find(|point| point.pc == Pc::Exit)
        .unwrap()
        .start;
    for offset in (0..code.artifact().code().len()).step_by(4) {
        let artifact = code.artifact().with_trap(offset);
        capture(&artifact);
        let instrumented = arena.publish(Arc::new(artifact)).unwrap();
        let mut state = input();
        let before = state.clone();
        match unsafe { thread.run(&instrumented, &mut state, window.base()) }.unwrap() {
            Stop::Fault(fault) => {
                assert_eq!((fault.signal(), fault.address()), (libc::SIGTRAP, PC));
                let mut expected = before;
                expected.window_base = window.base();
                if offset as u32 >= committed {
                    expected.exit = exit.encode(4);
                }
                assert_eq!(state, expected, "offset={offset}");
                captured += 1;
            }
            Stop::Boundary(kind) => {
                assert_eq!(kind, exit);
                assert_eq!(state, completed(&before, &window, exit, 4));
            }
            other => panic!("unexpected ISB recovery result: {other:?}"),
        }
    }
    assert!(captured > 4);
    eprintln!("ISB recovery: {captured} actual BRK captures; full Frame and original PC retained");
}

/// 任意一词被打断都不能丢失已执行 IC 的行：恢复 PC 越过 IC 时行必已记入；
/// 仍停在 IC 时可以尚未记入或已记入（重试重复记录无害）。
#[test]
fn every_reachable_ic_step_keeps_the_line_once_the_guest_pc_advances() {
    native::require_support();
    let window = window();
    initialize(&window);
    let mut arena = Arena::new(1 << 20).unwrap();
    let mut thread = ExecutionThread::new().unwrap();
    let address = window.page_size() as u64 + 7;
    let code = executable(Isa::A64, &0xd50b_753cu32.to_le_bytes());
    let (mut retried, mut advanced) = (0, 0);
    for offset in (0..code.artifact().code().len()).step_by(4) {
        let artifact = code.artifact().with_trap(offset);
        capture(&artifact);
        let instrumented = arena.publish(Arc::new(artifact)).unwrap();
        let mut state = input();
        state.gpr[28] = address;
        let before = state.clone();
        let stop = unsafe { thread.run(&instrumented, &mut state, window.base()) }.unwrap();
        let mut architectural = state.clone();
        (architectural.pc, architectural.exit) = (before.pc, before.exit);
        architectural.window_base = before.window_base;
        architectural.ic_count = 0;
        architectural.ic_lines = before.ic_lines;
        assert_eq!(architectural, before, "offset={offset}");
        let recorded = &state.ic_lines[..state.ic_count as usize];
        assert!(
            recorded.iter().all(|&line| line == address),
            "offset={offset}"
        );
        match (stop, state.pc) {
            (Stop::Fault(fault), PC) => {
                assert_eq!(fault.signal(), libc::SIGTRAP);
                assert!(recorded.len() <= 1, "offset={offset}");
                retried += 1;
            }
            (_, pc) => {
                assert_eq!(pc, PC + 4, "offset={offset}");
                assert_eq!(recorded, [address], "offset={offset}");
                advanced += 1;
            }
        }
    }
    assert!(retried > 4 && advanced > 0);
    eprintln!(
        "IC recovery: {retried} retries at IC, {advanced} completions with the line recorded"
    );
}
