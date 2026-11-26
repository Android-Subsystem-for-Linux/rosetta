//! 每个可达机器字的真实 BRK，覆盖默认恢复、binary completion 和冷出口。

use super::*;

/// 出口目标提交（Pc::Target）或冷出口描述写入（Pc::Exit）开始的偏移。
fn first_exit_commit(artifact: &Artifact) -> usize {
    artifact
        .state_points()
        .iter()
        .find(|point| {
            matches!(
                point.pc,
                crate::recovery::Pc::Target
                    | crate::recovery::Pc::TargetRegister(_)
                    | crate::recovery::Pc::TargetConstant(_)
                    | crate::recovery::Pc::Exit
            )
        })
        .expect("every artifact has a committed exit")
        .start as usize
}

#[test]
fn native_brk_recovery_keeps_opaque_pstate_for_default_binary_and_cold_exit_layouts() {
    let mut arena = Arena::new(1 << 20).unwrap();
    let mut thread = ExecutionThread::new().unwrap();
    for case in Case::all()
        .into_iter()
        .filter(|case| case.name != "native-add")
    {
        let artifact = Compiler::compile(
            Source::new(Isa::A64, PC, &case.word.to_le_bytes()[..]).unwrap(),
            target(),
        )
        .unwrap();
        let completion = matches!(case.name, "binary-adds" | "binary-add");
        assert_eq!(
            artifact
                .layouts()
                .iter()
                .any(|layout| layout.complete_binary.is_some()),
            completion
        );
        let exit_commit = first_exit_commit(&artifact);
        let native_adds = artifact
            .code()
            .as_chunks::<4>()
            .0
            .iter()
            .position(|word| u32::from_le_bytes(*word) == 0xab01_0000)
            .map(|position| position * 4);
        if case.name == "native-adds" {
            assert_eq!(native_adds, Some(0));
        }
        let before = input(OPAQUE[1]);
        let after = case.after(&before);
        let mut captured = 0;
        let mut unreachable = 0;
        let mut entry_captured = false;
        for offset in (0..artifact.code().len()).step_by(4) {
            let instrumented = artifact.with_trap(offset);
            if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
                let directory = std::path::Path::new(&directory);
                std::fs::create_dir_all(directory).unwrap();
                let stem = format!("pstate-{}-{offset:04}", case.name);
                std::fs::write(directory.join(format!("{stem}.code")), instrumented.code())
                    .unwrap();
                std::fs::write(
                    directory.join(format!("{stem}.source")),
                    case.word.to_le_bytes(),
                )
                .unwrap();
                std::fs::write(
                    directory.join(format!("{stem}.points")),
                    format!(
                        "{:#?}\n{:#?}",
                        instrumented.state_points(),
                        instrumented.layouts()
                    ),
                )
                .unwrap();
            }
            let instrumented = arena.publish(&instrumented).unwrap();
            let mut state = before.clone();
            match unsafe { thread.run(&instrumented, &mut state, 0) }.unwrap() {
                Stop::Interrupted => panic!("unexpected control notice in unbound recovery test"),
                Stop::Fault(fault) => {
                    assert_eq!(fault.signal(), libc::SIGTRAP);
                    assert_eq!(
                        fault.native_pc,
                        Some(
                            instrumented.mapping.execute.as_ptr() as u64
                                + instrumented.offset as u64
                                + offset as u64
                        )
                    );
                    let changed =
                        completion || native_adds.is_some_and(|position| offset >= position + 4);
                    let mut expected = if changed {
                        after.clone()
                    } else {
                        before.clone()
                    };
                    expected.pc = match case.kind {
                        ExitKind::Syscall => PC,
                        ExitKind::Jump if offset < exit_commit => PC,
                        ExitKind::Jump => case.next_pc,
                        _ if case.name == "native-adds" && offset == 0 => PC,
                        _ => PC + 4,
                    };
                    assert_frame(&state, &expected);
                    assert_eq!(state.flags & !NZCV, OPAQUE[1]);
                    captured += 1;
                    entry_captured |= offset == 0;
                }
                Stop::Boundary(kind) => {
                    assert_eq!(kind, case.kind);
                    assert_frame(&state, &after);
                    unreachable += 1;
                }
            }
        }
        assert!(
            entry_captured,
            "original artifact entry BRK must be reached"
        );
        eprintln!(
            "PSTATE {}: captured={captured} unreachable={unreachable} completion={completion}",
            case.name
        );
    }
}
