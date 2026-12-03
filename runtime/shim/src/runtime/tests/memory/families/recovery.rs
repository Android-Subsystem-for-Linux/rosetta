//! BRK 提交判断只依赖未插桩产物的 memory span，独立于恢复后的 PC。

use super::*;

pub(super) fn cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for access in [Access::Load, Access::Store] {
        cases.extend([
            Case::pair(false, 2, access, [16, 17], 28, 3),
            Case::pair(false, 0, access, [27, 28], 18, 1),
            Case::pair(false, 2, access, [18, 27], 31, 1),
            Case::pair(false, 2, access, [16, 17], 16, 3),
            Case::pair(false, 2, access, [0, 1], 28, 2),
            Case::pair(true, 2, access, [31, 0], 28, 3),
            Case::pair(true, 1, access, [16, 17], 31, 1),
            Case::pair(true, 0, access, [30, 31], 16, 2),
        ]);
        for size in 0..=4 {
            cases.extend([
                Case::simd_single(size, access, 31, 28, 3),
                Case::simd_single(size, access, 0, 31, 1),
                Case::simd_index(size, access, 31, 27, 28, 6, true),
                Case::simd_index(size, access, 31, 28, 31, 3, true),
                Case::simd_index(size, access, 31, 1, 1, 3, true),
                Case::simd_index(size, access, 31, 28, 28, 3, true),
            ]);
        }
    }
    cases.push(Case::pair(false, 1, Access::Load, [16, 17], 28, 3));
    cases.push(Case::pair(false, 2, Access::Store, [16, 16], 28, 3));
    cases.push(Case::pair(false, 2, Access::Store, [31, 31], 31, 1));
    for size in 0..=2 {
        cases.push(Case::simd_literal(size, 31));
    }
    cases
}

#[test]
fn every_pair_and_simd_native_word_recovers_without_repeating_access() {
    let mut harness = Harness::new("pair-simd-precise");
    let mut window = Window::new();
    let mut captured = 0;
    let mut unreachable = 0;
    for (index, case) in cases().into_iter().enumerate() {
        window.reset();
        let before = before(&case);
        let before_memory = window.bytes().to_vec();
        let mut after_memory = before_memory.clone();
        let after = case.after(&before, &mut after_memory);
        let artifact = harness.artifact(case.word);
        let memory_start = memory_offset(&artifact, case.word);
        let memory_end = memory_start + 4;
        let mut case_captured = 0;
        let mut case_unreachable = 0;
        let mut memory_captured = false;
        for offset in (0..artifact.code().len()).step_by(4) {
            window.reset();
            let mut state = before.clone();
            let executable = harness.publish(case.word, artifact.with_trap(offset));
            let result = unsafe {
                harness
                    .thread
                    .run(&executable, &mut state, window.base as u64)
            }
            .unwrap();
            match result {
                Stop::Fault(fault) => {
                    assert_eq!(fault.signal(), libc::SIGTRAP, "{case:?} native {offset}");
                    assert_eq!(
                        fault.native_pc,
                        Some(
                            executable.mapping.execute.as_ptr() as u64
                                + executable.offset as u64
                                + offset as u64
                        ),
                        "injected BRK must be the actual fault site"
                    );
                    memory_captured |= offset == memory_start;
                    let committed = offset >= memory_end;
                    let mut expected = if committed {
                        after.clone()
                    } else {
                        before.clone()
                    };
                    expected.pc = if committed { PC + 4 } else { PC };
                    architectural_eq(&state, &expected);
                    if committed {
                        assert_eq!(window.bytes(), after_memory, "{case:?} native {offset}");
                    } else {
                        assert_eq!(window.bytes(), before_memory, "{case:?} native {offset}");
                    }
                    captured += 1;
                    case_captured += 1;
                }
                Stop::Boundary(ExitKind::Fallthrough) => {
                    architectural_eq(&state, &after);
                    assert_eq!(
                        window.bytes(),
                        after_memory,
                        "unreached BRK must still complete exactly one guest access"
                    );
                    unreachable += 1;
                    case_unreachable += 1;
                }
                other => panic!("{case:?} native {offset}: {other:?}"),
            }
        }
        assert!(
            memory_captured,
            "real memory-word BRK must be reached: {case:?}"
        );
        let detail = format!(
            "case={index} source={:08x} memory_word={memory_start} captured={case_captured} unreachable={case_unreachable}\n{case:?}\n",
            case.word
        );
        eprint!("{detail}");
        if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
            let directory = std::path::Path::new(&directory);
            std::fs::create_dir_all(directory).unwrap();
            std::fs::write(
                directory.join(format!("pair-simd-recovery-{index}.case")),
                detail,
            )
            .unwrap();
        }
        window.reset();
    }
    assert!(captured > 100);
    eprintln!("pair/SIMD precise: {captured} native captures; {unreachable} unreachable");
}
