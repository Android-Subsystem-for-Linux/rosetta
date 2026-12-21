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
        .candidate_fast(
            Isa::A64,
            0x1000,
            fast_key,
            || None,
            |_| {
                assert!(
                    active.reader.try_write().is_ok(),
                    "reader lock must be released before invoking read_segments"
                );
                Source::new(Isa::A64, 0x1000, bytes.clone()).ok()
            },
        )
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

    let rebased_a64 = Source::new(Isa::A64, 0x9000, a64_bytes.clone()).unwrap();
    let rebased_x64 = Source::new(Isa::X64, 0xa000, x64_bytes.clone()).unwrap();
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

    // 预扫描读取 16 B（含块尾后任意相邻字节）时，通过惰性短前缀键同样直接命中 SHC3。
    let mut a64_page = a64_bytes.clone();
    a64_page.extend_from_slice(&0xa9bf_7bfdu32.to_le_bytes()); // 相邻下一函数 stp x29, x30, [sp, #-16]!
    assert_eq!(a64_page.len(), FAST_PREFIX_BYTES);
    let a64_full_key = Cache::fast_key(Isa::A64, 0x9000, &a64_page);
    let a64_hit = cache
        .candidate_fast(
            Isa::A64,
            0x9000,
            a64_full_key,
            || {
                crate::frontend::Block::short_prefix_len(
                    Isa::A64,
                    0x9000,
                    &a64_page,
                    4096,
                    target.guest_a64(),
                    MIN_INSTRUCTIONS,
                )
                .map(|len| Cache::fast_key(Isa::A64, 0x9000, &a64_page[..len]))
            },
            |specs| {
                assert_eq!(specs, &[(0, a64_bytes.len() as u32)]);
                Source::new(Isa::A64, 0x9000, a64_bytes.clone()).ok()
            },
        )
        .expect("short A64 block must hit prescan fast path despite trailing bytes");
    assert_eq!(a64_hit.code, expected_a64.code());

    let mut x64_page = x64_bytes.clone();
    x64_page.extend_from_slice(&[
        0x55, 0x48, 0x89, 0xe5, 0x48, 0x83, 0xec, 0x10, 0x31, 0xc0, 0xc9, 0xc3, 0x90,
    ]);
    assert_eq!(x64_page.len(), FAST_PREFIX_BYTES);
    let x64_full_key = Cache::fast_key(Isa::X64, 0xa000, &x64_page);
    let x64_hit = cache
        .candidate_fast(
            Isa::X64,
            0xa000,
            x64_full_key,
            || {
                crate::frontend::Block::short_prefix_len(
                    Isa::X64,
                    0xa000,
                    &x64_page,
                    4096,
                    target.guest_a64(),
                    MIN_INSTRUCTIONS,
                )
                .map(|len| Cache::fast_key(Isa::X64, 0xa000, &x64_page[..len]))
            },
            |specs| {
                assert_eq!(specs, &[(0, x64_bytes.len() as u32)]);
                Source::new(Isa::X64, 0xa000, x64_bytes.clone()).ok()
            },
        )
        .expect("short x64 block must hit prescan fast path despite trailing bytes");
    assert_eq!(x64_hit.code, expected_x64.code());
}

#[test]
fn writer_only_maps_meta_and_current_table_not_data_or_previous() {
    let directory = Directory::new();
    let target = target();
    let budget = Budget {
        bytes: Budget::DEFAULT.bytes,
        packages: 4,
    };
    let group_dir = directory.group(target);
    {
        let cache = Cache::start_with(target, directory.path(), budget).unwrap();
        // 写入 3 个包触发第 1 -> 2 代轮换，使磁盘同时存在第 1 代（previous）与第 2 代（current）。
        for fill in [0xd503_201f, 0xd503_203f, 0xd503_205f] {
            cache.store_artifact(artifact(0x1000, fill));
            cache.flush();
        }
    }
    assert!(Generation::path(&group_dir, 1, "table").exists());
    assert!(Generation::path(&group_dir, 2, "table").exists());

    // 独立打开 StoreWriter，校验 /proc/self/maps 只含 meta 与 2.table，绝不映射 *.data 或 1.table。
    let writer = super::store::StoreWriter::open(&group_dir, budget).unwrap();
    let maps = fs::read_to_string("/proc/self/maps").unwrap();
    let prefix = group_dir.to_string_lossy();
    let mapped_files: Vec<&str> = maps
        .lines()
        .filter_map(|line| line.split_whitespace().last())
        .filter(|path| path.starts_with(prefix.as_ref()))
        .collect();
    assert!(
        mapped_files.iter().any(|p| p.ends_with("/meta")),
        "writer must map meta: {mapped_files:?}"
    );
    assert!(
        mapped_files
            .iter()
            .any(|p| p.ends_with("/0000000000000002.table")),
        "writer must map current table: {mapped_files:?}"
    );
    assert!(
        !mapped_files.iter().any(|p| p.ends_with(".data")),
        "writer must not mmap any .data file: {mapped_files:?}"
    );
    assert!(
        !mapped_files
            .iter()
            .any(|p| p.ends_with("/0000000000000001.table")),
        "writer must not mmap previous .table file: {mapped_files:?}"
    );
    drop(writer);

    // 外部截断上一代 .data 后重开 StoreWriter：无需 mmap 即可识别并清理残缺旧代。
    fs::write(Generation::path(&group_dir, 1, "data"), &[]).unwrap();
    let _writer = super::store::StoreWriter::open(&group_dir, budget).unwrap();
    assert!(
        !Generation::path(&group_dir, 1, "table").exists(),
        "corrupt previous generation should be pruned on writer open"
    );
    assert!(Generation::path(&group_dir, 2, "table").exists());
}
