//! Jcc 不提交架构副作用；任一可达发射词的 BRK 都必须保留完整 x64 状态。
use super::*;

#[test]
fn every_reachable_condition_word_preserves_architecture_and_deferred_flags() {
    let mut arena = Arena::new(4 << 20).unwrap();
    let mut thread = ExecutionThread::new().unwrap();
    let mut captured = 0;
    let mut unreached = 0;
    for condition in CONDITIONS {
        let artifact = Compiler::compile(
            Source::new(Isa::X64, 0x1000, condition.bytes(&[])).unwrap(),
            target(),
        )
        .unwrap();
        for offset in (0..artifact.code().len()).step_by(4) {
            let trapped = artifact.with_trap(offset);
            capture(&trapped);
            let code = arena.publish(Arc::new(trapped)).unwrap();
            for record in [None].into_iter().chain(DEFERRED.into_iter().map(Some)) {
                for status in [0, 0x8d5] {
                    let mut before = frame(Isa::X64);
                    before.pc = 0x1000;
                    before.flags = OPAQUE | status;
                    let flags = if let Some(case) = record {
                        before.deferred = case.record;
                        OPAQUE | case.flags
                    } else {
                        before.flags
                    };
                    let (mut expected, exit) = condition.expected(&before, 0, flags);
                    let mut actual = before.clone();
                    // SAFETY: only this finite fragment's code contains BRK; no guest memory access.
                    match unsafe { thread.run(&code, &mut actual, 0) }.unwrap() {
                        Stop::Fault(fault) => {
                            assert_eq!(fault.signal(), libc::SIGTRAP);
                            assert!(
                                actual.pc == before.pc || actual.pc == expected.pc,
                                "{} offset={offset:#x} pc={:#x}",
                                condition.name,
                                actual.pc
                            );
                            expected.pc = actual.pc;
                            assert_architecture(&actual, &expected);
                            captured += 1;
                        }
                        Stop::Boundary(kind) => {
                            assert_eq!(kind, exit);
                            assert_architecture(&actual, &expected);
                            unreached += 1;
                        }
                        other => panic!("{} offset={offset:#x}: {other:?}", condition.name),
                    }
                }
            }
        }
    }
    assert!(captured > 1000);
    eprintln!("x64 Jcc BRK captured={captured}; unreachable_not_passed={unreached}");
}
