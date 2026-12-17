use super::*;

#[test]
fn writer_recovery_advances_generation_so_existing_readers_remap() {
    let directory = Directory::new();
    let target = target();
    let initial = artifact(0x1000, 0xd503_201f);
    let writer = Cache::start(target, directory.path()).unwrap();
    writer.store_artifact(initial.clone());
    writer.flush();

    // 旧读者已映射到第 1 代，其 mapped_gen == 1。
    let reader = Cache::start(target, directory.path()).unwrap();
    reader.flush();
    assert!(hit(&reader, &initial).is_some());

    // 外部截断第 1 代数据文件后，新写者触发恢复分支：代号单调推进到第 2 代而非原地重置为 1。
    let gen1_data = Generation::path(&directory.group(target), 1, "data");
    fs::write(&gen1_data, &[]).unwrap();

    let recovered_writer = Cache::start(target, directory.path()).unwrap();
    let after = artifact(0x2000, 0xd503_203f);
    recovered_writer.store_artifact(after.clone());
    recovered_writer.flush();

    assert!(Generation::path(&directory.group(target), 2, "data").exists());
    assert!(
        hit(&reader, &after).is_some(),
        "existing reader at gen 1 must observe monotonic gen 2 and remap"
    );
}

#[test]
fn readonly_cache_reopens_after_cleared_directory_on_miss_threshold() {
    let directory = Directory::new();
    let target = target();
    let seed = artifact(0x1000, 0xd503_201f);
    {
        let writer = Cache::start(target, directory.path()).unwrap();
        writer.store_artifact(seed.clone());
        writer.flush();
    }

    let reader = Cache::start(target, directory.path()).unwrap();
    reader.flush();
    assert!(hit(&reader, &seed).is_some());

    // 模拟 Android 清空 code_cache 并由另一进程重建全新 meta inode。
    fs::remove_dir_all(directory.group(target)).unwrap();
    let replacement = artifact(0x2000, 0xd503_203f);
    {
        let writer = Cache::start(target, directory.path()).unwrap();
        writer.store_artifact(replacement.clone());
        writer.flush();
    }

    // 连续冷未命中达阈值后，只读进程经 stat 发现 meta inode 变化并重映射命中新包。
    let mut found = false;
    for _ in 0..=INODE_CHECK_MISS_THRESHOLD {
        if hit(&reader, &replacement).is_some() {
            found = true;
            break;
        }
    }
    assert!(
        found,
        "reader should detect replaced meta inode within INODE_CHECK_MISS_THRESHOLD misses"
    );
}

#[test]
fn candidate_fast_releases_reader_lock_before_reading_segments() {
    let directory = Directory::new();
    let target = target();
    let pkg = artifact(0x1000, 0xd503_201f);
    let cache = Cache::start(target, directory.path()).unwrap();
    cache.store_artifact(pkg.clone());
    cache.flush();

    let bytes = pkg.source().segments()[0].bytes().to_vec();
    let fast_key = Cache::fast_key(Isa::A64, 0x1000, &bytes[..FAST_PREFIX_BYTES]);
    let active = cache.active.as_ref().expect("active cache");
    let loaded = cache
        .candidate_fast(Isa::A64, 0x1000, fast_key, |_| {
            assert!(
                active.reader.try_write().is_ok(),
                "reader lock must be released before invoking read_segments"
            );
            Source::new(Isa::A64, 0x1000, bytes.clone()).ok()
        })
        .expect("fast candidate should hit");
    assert_eq!(loaded.code, pkg.code());
}

#[test]
fn short_blocks_use_actual_source_bytes_for_fast_key() {
    let directory = Directory::new();
    let target = target().with_x64_address_width(X64AddressWidth::Bits48);
    // 3 条 A64 指令共 12 B（< FAST_PREFIX_BYTES = 16 B）。
    let a64_words = [0xd503_201fu32, 0x9100_0400, 0xd65f_03c0];
    let a64_bytes: Vec<_> = a64_words.into_iter().flat_map(u32::to_le_bytes).collect();
    assert!(a64_bytes.len() < FAST_PREFIX_BYTES);
    let a64_short = Compiler::compile(
        Source::new(Isa::A64, 0x1000, a64_bytes.clone()).unwrap(),
        target,
    )
    .unwrap();
    assert_eq!(a64_short.instruction_count(), MIN_INSTRUCTIONS);

    // 3 条 x64 指令共 3 B（< FAST_PREFIX_BYTES = 16 B）。
    let x64_bytes = vec![0x90u8, 0x90, 0xc3];
    let x64_short = Compiler::compile(
        Source::new(Isa::X64, 0x2000, x64_bytes.clone()).unwrap(),
        target,
    )
    .unwrap();
    assert_eq!(x64_short.instruction_count(), MIN_INSTRUCTIONS);

    let cache = Cache::start(target, directory.path()).unwrap();
    cache.store_artifact(a64_short.clone());
    cache.store_artifact(x64_short.clone());
    cache.flush();
    assert_eq!(cache.len(), 2);

    // 同内容短块不依赖块尾后的相邻字节，重复存储不产生重复槽，重定位后精确命中。
    cache.store_artifact(a64_short.clone());
    cache.store_artifact(x64_short.clone());
    cache.flush();
    assert_eq!(cache.len(), 2);

    let rebased_a64 = Source::new(Isa::A64, 0x9000, a64_bytes).unwrap();
    let rebased_x64 = Source::new(Isa::X64, 0xa000, x64_bytes).unwrap();
    let expected_a64 = Compiler::compile(rebased_a64.clone(), target).unwrap();
    let expected_x64 = Compiler::compile(rebased_x64.clone(), target).unwrap();
    assert_eq!(
        lookup(&cache, 0x9000, &rebased_a64, &[]).unwrap().code,
        expected_a64.code()
    );
    assert_eq!(
        lookup(&cache, 0xa000, &rebased_x64, &[]).unwrap().code,
        expected_x64.code()
    );
}
