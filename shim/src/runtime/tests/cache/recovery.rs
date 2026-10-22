//! 对实际 cache 指令及冷通知出口的每个可达 native 词插入真实 BRK。
use super::*;
use crate::recovery::Pc;

#[test]
fn every_reachable_ic_and_isb_step_recovers_the_uncommitted_guest_instruction() {
    native::require_support();
    let window = window();
    initialize(&window);
    let mut arena = Arena::new(1 << 20).unwrap();
    let mut thread = ExecutionThread::new().unwrap();
    let mut captured = 0;
    for (word, exit, register) in [
        (
            0xd50b_753cu32,
            ExitKind::CacheInvalidate {
                address: crate::ir::Register::Gpr(28),
            },
            Some(28),
        ),
        (0xd503_3fdf, ExitKind::InstructionSync, None),
    ] {
        let code = executable(Isa::A64, &word.to_le_bytes());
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
            if let Some(register) = register {
                state.gpr[register] = window.page_size() as u64 + 7;
            }
            let before = state.clone();
            match unsafe { thread.run(&instrumented, &mut state, window.base()) }.unwrap() {
                Stop::Fault(fault) => {
                    assert_eq!((fault.signal(), fault.address()), (libc::SIGTRAP, PC));
                    assert_eq!(
                        fault.native_pc,
                        Some(
                            instrumented.mapping.execute.as_ptr() as u64
                                + instrumented.offset as u64
                                + offset as u64
                        )
                    );
                    let mut expected = before;
                    expected.window_base = window.base();
                    if offset as u32 >= committed {
                        expected.exit = exit.encode(4);
                    }
                    assert_eq!(state, expected, "source={word:08x} offset={offset}");
                    captured += 1;
                }
                Stop::Boundary(kind) => {
                    assert_eq!(kind, exit);
                    assert_eq!(state, completed(&before, &window, exit, 4));
                }
                other => panic!("unexpected cache recovery result: {other:?}"),
            }
        }
    }
    assert!(captured > 12);
    eprintln!(
        "cache recovery: {captured} actual BRK captures; full Frame and original IC/ISB PC retained"
    );
}
