use super::*;
use crate::runtime::tests::target;

#[test]
fn every_reachable_native_instruction_recovers_full_supported_state() {
    let binary = std::env::current_exe().unwrap();
    let directory = binary.parent().unwrap();
    let mut captured = 0;
    let mut unreachable = 0;
    for case in (0..28).filter(|case| *case != 3) {
        let artifact = Compiler::compile(source(case), target()).unwrap();
        for offset in (0..artifact.code().len()).step_by(4) {
            let path = directory.join(format!("recovery-{}-{case}-{offset}", std::process::id()));
            let result = run_child(&binary, case, offset as isize, &path);
            if result == 3 {
                unreachable += 1;
                continue;
            }
            assert_eq!(result, 0, "case {case} native offset {offset}");
            let bytes = std::fs::read(&path).unwrap();
            std::fs::remove_file(&path).unwrap();
            let words: Vec<_> = bytes
                .as_chunks::<8>()
                .0
                .iter()
                .map(|bytes| u64::from_ne_bytes(*bytes))
                .collect();
            assert_eq!(words.len(), 207);
            assert_eq!(words[0], MAGIC);
            if case == 27 && words[1] == libc::SIGBUS as u64 {
                // The unaligned-SP load takes the real hardware SP alignment
                // fault before any later injected BRK; it still recovers the
                // complete state at the load, but the BRK point is unreached.
                assert_eq!(&words[3..107], &frame_words(&expected(case, BASE)));
                unreachable += 1;
                continue;
            }
            assert_eq!(words[1], libc::SIGTRAP as u64);
            assert_eq!(words[2], offset as u64);
            if (18..=26).contains(&case) {
                let memory = artifact
                    .state_points()
                    .iter()
                    .find(|point| point.memory)
                    .unwrap();
                if offset as u32 >= memory.end {
                    // 独立于恢复器返回的 PC 判断提交边界，不能让旧 PC 和
                    // 旧结果同时错误时仍被“按返回 PC 选预期值”掩盖。
                    assert_eq!(
                        words[35],
                        source(case).end(),
                        "load committed: case {case} offset {offset}"
                    );
                }
            }
            if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
                let directory = std::path::Path::new(&directory);
                std::fs::create_dir_all(directory).unwrap();
                let stem = format!("recovery-{case}-{offset:04}");
                std::fs::write(directory.join(format!("{stem}.capture")), &bytes).unwrap();
                std::fs::write(
                    directory.join(format!("{stem}.code")),
                    artifact.with_trap(offset).code(),
                )
                .unwrap();
                std::fs::write(
                    directory.join(format!("{stem}.points")),
                    format!("{:#?}", artifact.state_points()),
                )
                .unwrap();
            }
            let expected = frame_words(&expected(case, words[35]));
            for index in 0..104 {
                if source(case).isa() == Isa::X64 && (16..31).contains(&index) {
                    continue;
                }
                assert_eq!(
                    words[3 + index],
                    expected[index],
                    "case {case} native offset {offset} state word {index}, pc={:#x}",
                    words[35]
                );
            }
            captured += 1;
        }
    }
    assert!(captured > 40);
    println!(
        "precise recovery: captured={captured} unreachable={unreachable}; all supported architectural words compared"
    );
}

#[test]
fn actual_guest_load_fault_recovers_all_gprs_vectors_and_flags() {
    let binary = std::env::current_exe().unwrap();
    let path = binary
        .parent()
        .unwrap()
        .join(format!("recovery-{}-fault", std::process::id()));
    assert_eq!(run_child(&binary, 3, -1, &path), 0);
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    let words: Vec<_> = bytes
        .as_chunks::<8>()
        .0
        .iter()
        .map(|bytes| u64::from_ne_bytes(*bytes))
        .collect();
    assert_eq!(words.len(), 207);
    assert_eq!(words[0], MAGIC);
    assert_eq!(words[1], libc::SIGSEGV as u64);
    assert_eq!(&words[3..107], &frame_words(&expected(3, BASE)));
}

fn run_child(binary: &std::path::Path, case: usize, offset: isize, path: &std::path::Path) -> i32 {
    let output = std::process::Command::new(binary)
        .args([
            "--exact",
            "runtime::tests::recovery::capture::capture_child",
            "--test-threads=1",
            "--nocapture",
        ])
        .env("SHIM_RECOVERY_CASE", case.to_string())
        .env("SHIM_RECOVERY_OFFSET", offset.to_string())
        .env("SHIM_RECOVERY_FILE", path)
        .output()
        .unwrap();
    if output.status.code() == Some(3) {
        std::fs::remove_file(path).unwrap();
    }
    if !matches!(output.status.code(), Some(0 | 3)) {
        panic!(
            "child {:?}: {} {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    output.status.code().unwrap()
}
