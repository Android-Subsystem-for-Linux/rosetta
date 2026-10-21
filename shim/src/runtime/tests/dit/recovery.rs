//! 逐机器字 BRK；提交界线由实际 MSR/MRS/ADDS/出口 STR 的位置确定。

use super::{cases::Effect, *};
use crate::ir::Flags;

fn one_word(artifact: &Artifact, predicate: impl Fn(u32) -> bool) -> usize {
    let positions: Vec<_> = artifact
        .code()
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .filter_map(|(index, word)| predicate(u32::from_le_bytes(*word)).then_some(index * 4))
        .collect();
    assert_eq!(
        positions.len(),
        1,
        "fixture needs one independently recognizable effect"
    );
    positions[0]
}

fn first_exit_commit(artifact: &Artifact) -> usize {
    let store = 0xf900_0000 | ((Frame::EXIT / 8) << 10) | (28 << 5) | 17;
    artifact
        .code()
        .as_chunks::<4>()
        .0
        .iter()
        .position(|word| u32::from_le_bytes(*word) == store)
        .expect("exit has a single aligned descriptor STR")
        * 4
        + 4
}

fn at_trap(case: Case, before: &Frame, artifact: &Artifact, offset: usize) -> Frame {
    let dit_commit = one_word(artifact, |word| word == case.words(before)[0]) + 4;
    if offset < dit_commit {
        return before.clone();
    }
    let mut switched = before.clone();
    switched.flags ^= DIT;
    switched.pc = PC + 4;
    match case.effect {
        Effect::Add { register: 16, .. } => case.after(before),
        Effect::Add { register: 0, .. } => {
            let commit = one_word(artifact, |word| word == 0xab01_0000) + 4;
            if offset >= commit {
                case.after(before)
            } else {
                switched
            }
        }
        Effect::ReadDit(_) => {
            let commit = one_word(artifact, |word| word & !31 == 0xd53b_42a0) + 4;
            if offset >= commit {
                case.after(before)
            } else {
                switched
            }
        }
        Effect::None => {
            if case.kind == ExitKind::Fallthrough
                || (case.kind == ExitKind::Jump && offset >= first_exit_commit(artifact))
            {
                switched.pc = case.after(before).pc;
            }
            switched
        }
        Effect::Add { .. } => unreachable!("only representative x0/x16 destinations"),
    }
}

#[test]
#[ignore = "requires FEAT_DIT execution environment"]
fn every_reachable_word_recovers_current_dit_across_completion_and_cold_exits() {
    require_dit();
    let _restore = host::RestoreDit::capture();
    let mut arena = Arena::new(4 << 20).unwrap();
    let mut thread = ExecutionThread::new().unwrap();
    for initial in [false, true] {
        for case in Case::all() {
            let before = input(initial, OPAQUE[1]);
            let after = case.after(&before);
            let artifact = compile(&case.words(&before));
            let completions: Vec<_> = artifact
                .layouts()
                .iter()
                .filter_map(|layout| layout.complete_binary.as_ref())
                .collect();
            match case.name {
                "binary-preserve" => {
                    assert_eq!(completions.len(), 1);
                    assert_eq!(completions[0].flags, Flags::Preserve);
                }
                "binary-a64" => {
                    assert_eq!(completions.len(), 1);
                    assert_eq!(completions[0].flags, Flags::A64);
                }
                _ => assert!(completions.is_empty()),
            }
            let mut captured = 0;
            let mut unreachable = 0;
            let mut entry_captured = false;
            for offset in (0..artifact.code().len()).step_by(4) {
                let instrumented = artifact.with_trap(offset);
                let name = format!("brk-{}-{initial}-{offset:04}", case.name);
                let code = arena.publish(Arc::new(instrumented)).unwrap();
                let mut state = before.clone();
                let result = unsafe { thread.run(&code, &mut state, 0) }.unwrap();
                // 先保留每个 captured/unreachable 的观测，避免全局计数掩盖漏跑。
                record(
                    &name,
                    code.artifact(),
                    &format!("offset={offset} stop={result:?}\nframe={state:#?}"),
                );
                match result {
                    Stop::Interrupted => {
                        panic!("unexpected control notice in unbound recovery test")
                    }
                    Stop::Fault(fault) => {
                        assert_eq!(fault.signal(), libc::SIGTRAP, "{name}");
                        assert_eq!(
                            fault.native_pc,
                            Some(native_address(&code, offset)),
                            "{name}"
                        );
                        let expected = at_trap(case, &before, &artifact, offset);
                        assert_frame(&state, &expected);
                        assert_eq!(state.window_base, 0);
                        captured += 1;
                        entry_captured |= offset == 0;
                    }
                    Stop::Boundary(kind) => {
                        assert_eq!(kind, case.kind, "{name}");
                        assert_frame(&state, &after);
                        assert_eq!(state.window_base, 0);
                        unreachable += 1;
                    }
                }
            }
            assert!(
                entry_captured,
                "{} original entry BRK must be reached",
                case.name
            );
            assert_eq!(captured + unreachable, artifact.code().len() / 4);
            eprintln!(
                "DIT {} initial={initial}: captured={captured} unreachable={unreachable}",
                case.name
            );
        }
    }
}
