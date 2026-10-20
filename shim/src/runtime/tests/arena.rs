use super::*;

#[test]
fn arena_keeps_multiple_published_artifacts_alive_across_threads() {
    let mut arena = Arena::new(65536).unwrap();
    let mut executables = Vec::new();
    for value in [1, 2, 0xffff] {
        let bytes = (0xd280_0000u32 | (value << 5)).to_le_bytes();
        let artifact = Arc::new(
            Compiler::compile(Source::new(Isa::A64, 0x1000, &bytes[..]).unwrap(), target())
                .unwrap(),
        );
        executables.push((value, arena.publish(artifact).unwrap()));
    }
    assert!(arena.remaining() < 65536);
    drop(arena);
    // 移动的是执行实例，Frame 和入口 ABI 不携带前一条原生线程的 TLS。
    std::thread::spawn(move || {
        for (value, code) in executables {
            let mut state = frame(Isa::A64);
            assert_eq!(
                unsafe { run(&code, &mut state, 0) }.unwrap(),
                ExitKind::Fallthrough
            );
            assert_eq!(state.gpr[0], u64::from(value));
        }
    })
    .join()
    .unwrap();
}

#[test]
fn arena_budget_failure_does_not_consume_space_or_recompile() {
    let mut arena = Arena::new(65536).unwrap();
    let bytes: Vec<_> = [0x8b01_0000u32; 16384]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    let artifact = Arc::new(
        Compiler::compile(Source::new(Isa::A64, 0, &bytes[..]).unwrap(), target()).unwrap(),
    );
    assert!(artifact.code().len() > 65536);
    let error = arena
        .publish(artifact)
        .err()
        .expect("budget must reject oversized code");
    assert_eq!(error.kind(), std::io::ErrorKind::OutOfMemory);
    assert_eq!(arena.remaining(), 65536);
}
