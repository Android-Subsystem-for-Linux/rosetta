use super::*;

#[test]
fn arena_keeps_multiple_published_artifacts_alive_across_threads() {
    let mut arena = Arena::new(65536).unwrap();
    let mut executables = Vec::new();
    for value in [1, 2, 0xffff] {
        let bytes = (0xd280_0000u32 | (value << 5)).to_le_bytes();
        let artifact =
            Compiler::compile(Source::new(Isa::A64, 0x1000, &bytes[..]).unwrap(), target())
                .unwrap();
        executables.push((value, arena.publish(&artifact).unwrap()));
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
    let artifact =
        Compiler::compile(Source::new(Isa::A64, 0, &bytes[..]).unwrap(), target()).unwrap();
    assert!(artifact.code().len() > 65536);
    let error = arena
        .publish(&artifact)
        .err()
        .expect("budget must reject oversized code");
    assert_eq!(error.kind(), std::io::ErrorKind::OutOfMemory);
    assert_eq!(arena.remaining(), 65536);
}

#[test]
fn rewound_space_runs_the_new_code_on_this_and_another_thread() {
    let mut arena = Arena::new(65536).unwrap();
    let publish = |arena: &mut Arena, value: u32| {
        let bytes = (0xd280_0000u32 | (value << 5)).to_le_bytes(); // MOVZ X0,#value.
        let artifact =
            Compiler::compile(Source::new(Isa::A64, 0x1000, &bytes[..]).unwrap(), target())
                .unwrap();
        arena.publish(&artifact).unwrap()
    };
    let mark = arena.used();
    let old = publish(&mut arena, 7);
    let mut state = frame(Isa::A64);
    assert_eq!(
        unsafe { run(&old, &mut state, 0) }.unwrap(),
        ExitKind::Fallthrough
    );
    assert_eq!(state.gpr[0], 7);
    // Nothing executes the old handle again; it only keeps the mapping alive.
    unsafe { arena.rewind(mark) }.unwrap();
    let new = publish(&mut arena, 9);
    assert_eq!(new.offset, old.offset, "the rewound space is reused");
    let mut state = frame(Isa::A64);
    assert_eq!(
        unsafe { run(&new, &mut state, 0) }.unwrap(),
        ExitKind::Fallthrough
    );
    assert_eq!(state.gpr[0], 9);
    std::thread::spawn(move || {
        let mut state = frame(Isa::A64);
        assert_eq!(
            unsafe { run(&new, &mut state, 0) }.unwrap(),
            ExitKind::Fallthrough
        );
        assert_eq!(state.gpr[0], 9);
    })
    .join()
    .unwrap();
}

#[test]
fn rewind_punches_holes_in_unused_code_pages() {
    let mut arena = Arena::new(256 * 1024).unwrap();
    let bytes: Vec<_> = [0x9100_0400u32; 512]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    let artifact =
        Compiler::compile(Source::new(Isa::A64, 0x1000, bytes).unwrap(), target()).unwrap();
    let mut handles = Vec::new();
    while arena.remaining() > 32 * 1024 {
        handles.push(arena.publish(&artifact).unwrap());
    }
    let before = arena.backing_blocks().unwrap();
    assert!(before > 0, "published code must allocate backing blocks");
    // SAFETY: 测试内无执行线程持有已发布产物；先释放句柄再打洞回收。
    drop(handles);
    unsafe { arena.rewind(0) }.unwrap();
    let after = arena.backing_blocks().unwrap();
    assert!(
        after < before,
        "rewind(0) must release backing pages: before={before} after={after}"
    );
    let republished = arena.publish(&artifact).unwrap();
    assert_eq!(republished.offset, 0);
    let mut state = frame(Isa::A64);
    state.gpr[0] = 10;
    assert_eq!(
        unsafe { run(&republished, &mut state, 0) }.unwrap(),
        ExitKind::Fallthrough
    );
    assert_eq!(state.gpr[0], 522);
}

#[test]
fn owners_page_directory_handles_cross_page_padding_and_rewind() {
    let mut arena = Arena::new(256 * 1024).unwrap();
    let compile = |adds: usize, value: u32| {
        let mut words = vec![0x9100_0400u32; adds]; // ADD X0, X0, #1
        words.push(0xd280_0000u32 | (value << 5));
        let bytes: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        Compiler::compile(Source::new(Isa::A64, 0x1000, bytes).unwrap(), target()).unwrap()
    };
    let assert_owner = |mapping: &Mapping, base: u64, exe: &Arc<Executable>, inside: usize| {
        // SAFETY: 调用方保证 exe 与 mapping 在检查期间存活。
        let (found, rel) = unsafe { mapping.owner(base + (exe.offset + inside) as u64) }
            .expect("published offset must resolve");
        assert!(std::ptr::eq(found, Arc::as_ptr(exe)));
        assert_eq!(rel, inside as u32);
    };

    // 填满第 0 个 4 KiB 逻辑页（覆盖 slot 0..=63 与跨页边界），再发布一个跨 3 页以上的大产物。
    let small = compile(1, 1);
    let mut kept = Vec::new();
    while arena.used() < 4096 {
        kept.push(arena.publish(&small).unwrap());
    }
    let mark = arena.used();
    let multi_page = compile(2200, 2);
    assert!(multi_page.code().len() > 8192);
    let large = arena.publish(&multi_page).unwrap();
    let after_large = arena.publish(&compile(1, 3)).unwrap();
    let mapping = Arc::clone(&large.mapping);
    let base = mapping.execute.as_ptr() as u64;

    for exe in kept.iter().chain([&large, &after_large]) {
        let len = exe.code_len();
        for inside in [0, 4, len / 2, len - 4] {
            assert_owner(&mapping, base, exe, inside);
        }
        if len < len.next_multiple_of(64) {
            // SAFETY: 映射存活；验证 64 B 对齐尾部填充不命中。
            assert!(unsafe { mapping.owner(base + (exe.offset + len) as u64) }.is_none());
        }
    }
    let mid_page = ((large.offset >> 12) + 1) << 12;
    assert_owner(&mapping, base, &large, mid_page - large.offset);
    // SAFETY: 映射存活；未发布区域应返回 None。
    assert!(unsafe { mapping.owner(base + arena.used() as u64) }.is_none());

    // 部分 rewind 保留前 mark 字节并清除同页内残留目录项，随后可原地重新发布。
    drop((large, after_large));
    // SAFETY: 测试内无并发执行者。
    unsafe { arena.rewind(mark) }.unwrap();
    for exe in &kept {
        assert_owner(&mapping, base, exe, 0);
    }
    // SAFETY: 映射存活。
    assert!(unsafe { mapping.owner(base + mark as u64) }.is_none());
    assert!(unsafe { mapping.owner(base + mid_page as u64) }.is_none());
    let replacement = arena.publish(&compile(3, 9)).unwrap();
    assert_eq!(replacement.offset, mark);
    assert_owner(&mapping, base, &replacement, 0);

    // rewind(0) 清空全部目录后可从偏移 0 重新发布。
    drop((kept, replacement));
    // SAFETY: 测试内无并发执行者。
    unsafe { arena.rewind(0) }.unwrap();
    // SAFETY: 映射存活。
    assert!(unsafe { mapping.owner(base) }.is_none());
    let fresh = arena.publish(&compile(1, 11)).unwrap();
    assert_eq!(fresh.offset, 0);
    assert_owner(&mapping, base, &fresh, 0);
}
