mod recovery;

use super::{
    codec::CODEC_ZSTD_DICT,
    store::{Generation, HEADER_BYTES},
    *,
};
use crate::{
    backend::{Artifact, Compiler, RecoveryTable},
    source::{Bridge, Isa, Reads},
    target::{A64Features, X64AddressWidth},
};
use std::fs;

/// 测试用的缓存根目录，离开作用域时删除。
pub(in crate::runtime) struct Directory(PathBuf);

impl Directory {
    pub(in crate::runtime) fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "{}-{}-{}",
            module_path!().replace("::", "-"),
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub(in crate::runtime) fn path(&self) -> Option<PathBuf> {
        Some(self.0.clone())
    }

    fn group(&self, target: Target) -> PathBuf {
        self.0.join(Cache::group(target))
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn target() -> Target {
    let features = A64Features::new(false, false);
    Target::new(features, features).unwrap()
}

fn artifact(pc: u64, fill: u32) -> Artifact {
    let mut words = vec![fill; MIN_INSTRUCTIONS];
    words.push(0xd65f_03c0);
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    Compiler::compile(Source::new(Isa::A64, pc, bytes).unwrap(), target()).unwrap()
}

fn lookup(
    cache: &Cache,
    entry: u64,
    source: &Source,
    deferred: &[u64],
) -> Option<MaterializedPackage> {
    let key = Cache::key(entry, source, deferred);
    let fast_key = Cache::fast_key_for_source(entry, source);
    cache.candidate(key, fast_key, entry, source, deferred)
}

fn hit(cache: &Cache, artifact: &Artifact) -> Option<MaterializedPackage> {
    lookup(
        cache,
        artifact.entry(),
        artifact.source(),
        artifact.deferred(),
    )
}

#[test]
fn packages_survive_reconstruction_and_require_the_complete_key() {
    let directory = Directory::new();
    let target = target();
    let original = artifact(0x1000, 0xd503_201f);
    {
        let cache = Cache::start(target, directory.path()).unwrap();
        cache.store_artifact(original.clone());
        cache.flush();
        assert_eq!(cache.len(), 1);
        let found = hit(&cache, &original).unwrap();
        assert_eq!(found.code, original.code());
        assert_eq!(found.recovery, original.encode_recovery().unwrap());
    }
    {
        let cache = Cache::start(target, directory.path()).unwrap();
        cache.flush();
        let loaded = hit(&cache, &original).expect("a new process finds the stored package");
        assert_eq!(loaded.code, original.code());
        crate::runtime::tests::assert_cached_return(&loaded);
        let other = artifact(0x2000, 0xd503_201f);
        let rebased = hit(&cache, &other)
            .expect("the same address-independent source can move to another page");
        assert_eq!(rebased.entry, 0x2000);
        assert!(
            lookup(
                &cache,
                original.entry(),
                original.source(),
                &[original.entry() + 4]
            )
            .is_none()
        );
    }
    let other_target = Target::new(
        A64Features::new(false, false).with_crc(true),
        A64Features::new(false, false),
    )
    .unwrap();
    let cache = Cache::start(other_target, directory.path()).unwrap();
    cache.flush();
    assert!(hit(&cache, &original).is_none());
}

#[test]
fn a_package_published_by_another_process_is_found_without_refresh() {
    let directory = Directory::new();
    let target = target();
    let writer = Cache::start(target, directory.path()).unwrap();
    let published = artifact(0x1000, 0xd503_201f);
    writer.store_artifact(published.clone());
    writer.flush();

    // 新进程同步 mmap 附加，无需等待后台线程即可立即命中。
    let reader = Cache::start(target, directory.path()).unwrap();
    assert!(hit(&reader, &published).is_some());

    // 模拟写者在数据文件追加中途崩溃：在 data_tail 之后留下残缺尾部，
    // 读者忽略未发布字节，下一个写者从 data_tail 对齐位置覆盖续写。
    let data_path = Generation::path(&directory.group(target), 1, "data");
    let mut torn = fs::read(&data_path).unwrap();
    torn.extend_from_slice(&[0xff; 17]);
    fs::write(&data_path, &torn).unwrap();
    let next = artifact(0x2000, 0xd503_203f);
    writer.store_artifact(next.clone());
    writer.flush();
    assert!(hit(&reader, &next).is_some());
    assert!(hit(&reader, &published).is_some());
}

#[test]
fn fast_prescan_verifies_exact_bytes_and_handles_prefix_collisions() {
    let directory = Directory::new();
    let target = target();
    // 构造两个共享相同前 16 B（4 条 NOP）但第 5 条指令不同的 A64 块。
    let make = |tail_word: u32| {
        let mut words = vec![0xd503_201fu32; 4];
        words.push(tail_word);
        words.push(0xd65f_03c0);
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        Compiler::compile(Source::new(Isa::A64, 0x1000, bytes).unwrap(), target).unwrap()
    };
    let a = make(0x9100_0400);
    let b = make(0x9100_0800);
    let prefix = &a.source().segments()[0].bytes()[..FAST_PREFIX_BYTES];
    assert_eq!(
        prefix,
        &b.source().segments()[0].bytes()[..FAST_PREFIX_BYTES]
    );

    let cache = Cache::start(target, directory.path()).unwrap();
    cache.store_artifact(a.clone());
    cache.store_artifact(b.clone());
    cache.flush();

    let fast_key = Cache::fast_key(Isa::A64, 0x9000, prefix);
    let b_bytes = b.source().segments()[0].bytes().to_vec();
    let loaded = cache
        .candidate_fast(
            Isa::A64,
            0x9000,
            fast_key,
            || None,
            |specs| {
                assert_eq!(specs, &[(0, b_bytes.len() as u32)]);
                Source::new(Isa::A64, 0x9000, b_bytes.clone()).ok()
            },
        )
        .expect("fast pre-scan should resolve colliding prefix to exact package b");
    assert_eq!(loaded.entry, 0x9000);
    assert_eq!(loaded.code, b.code());

    // 若实际字节与两个已存包均不匹配，必须返回 None 回退正常编译。
    let mut modified = b_bytes.clone();
    modified[16] ^= 0xff;
    let miss = cache.candidate_fast(
        Isa::A64,
        0x9000,
        fast_key,
        || None,
        |_| Source::new(Isa::A64, 0x9000, modified.clone()).ok(),
    );
    assert!(miss.is_none());
}

#[test]
fn truncated_data_file_is_rejected_without_sigbus() {
    let directory = Directory::new();
    let target = target();
    let pkg = artifact(0x1000, 0xd503_201f);
    {
        let cache = Cache::start(target, directory.path()).unwrap();
        cache.store_artifact(pkg.clone());
        cache.flush();
    }
    let data_path = Generation::path(&directory.group(target), 1, "data");
    fs::write(&data_path, &[]).unwrap();
    let fresh = Cache::start(target, directory.path()).unwrap();
    assert!(hit(&fresh, &pkg).is_none());
}

#[test]
fn generations_rotate_and_hits_in_the_previous_one_move_forward() {
    let directory = Directory::new();
    let target = target();
    let budget = Budget {
        bytes: Budget::DEFAULT.bytes,
        packages: 4,
    };
    let cache = Cache::start_with(target, directory.path(), budget).unwrap();
    let [a, b, c, d] =
        [0xd503_201f, 0xd503_203f, 0xd503_205f, 0xd503_207f].map(|fill| artifact(0x1000, fill));
    for package in [&a, &b, &c, &d] {
        cache.store_artifact(package.clone());
        cache.flush();
    }
    // 第 1 代 {a, b}，第 2 代 {c, d}。命中 a 把它复制到当前代，当前代已满，轮换到
    // 第 3 代并删除第 1 代。
    assert!(hit(&cache, &a).is_some());
    cache.flush();
    assert!(!Generation::path(&directory.group(target), 1, "data").exists());
    // 在查询上一代 c/d（会异步 Promote 进第 3 代）前检查总包数，避免与后台线程竞态。
    assert_eq!(cache.len(), 3);
    assert!(hit(&cache, &b).is_none());
    for package in [&a, &c, &d] {
        assert!(hit(&cache, package).is_some());
    }
}

#[test]
fn a_corrupt_package_is_a_miss_without_discarding_valid_packages() {
    let directory = Directory::new();
    let target = target();
    let corrupt = artifact(0x1000, 0xd503_201f);
    let valid = artifact(0x2000, 0xd503_203f);
    {
        let cache = Cache::start(target, directory.path()).unwrap();
        cache.store_artifact(corrupt.clone());
        cache.store_artifact(valid.clone());
        cache.flush();
    }
    let data = Generation::path(&directory.group(target), 1, "data");
    let mut bytes = fs::read(&data).unwrap();
    bytes[HEADER_BYTES + 20] ^= 0x80;
    fs::write(&data, &bytes).unwrap();
    let cache = Cache::start(target, directory.path()).unwrap();
    cache.flush();
    assert!(hit(&cache, &corrupt).is_none());
    assert!(hit(&cache, &valid).is_some());
}

#[test]
fn an_unusable_directory_compiles_without_a_persistent_cache() {
    let directory = Directory::new();
    let target = target();
    fs::write(directory.group(target), b"not a directory").unwrap();
    let cache = Cache::start(target, directory.path()).unwrap();
    let package = artifact(0x1000, 0xd503_201f);
    cache.store_artifact(package.clone());
    cache.flush();
    assert!(hit(&cache, &package).is_none());
}

#[test]
fn a_cleared_directory_is_recreated_by_the_next_writer() {
    let directory = Directory::new();
    let target = target();
    let cache = Cache::start(target, directory.path()).unwrap();
    let first = artifact(0x1000, 0xd503_201f);
    cache.store_artifact(first.clone());
    cache.flush();
    fs::remove_dir_all(directory.group(target)).unwrap();
    let second = artifact(0x2000, 0xd503_203f);
    cache.store_artifact(second.clone());
    cache.flush();
    let fresh = Cache::start(target, directory.path()).unwrap();
    fresh.flush();
    assert!(hit(&fresh, &second).is_some());
    assert!(hit(&fresh, &first).is_none());
}

#[test]
fn cleared_directory_reacquires_live_lock_under_concurrent_writers() {
    let directory = Directory::new();
    let target = target();
    let writer_a = Arc::new(Cache::start(target, directory.path()).unwrap());
    let writer_b = Arc::new(Cache::start(target, directory.path()).unwrap());
    let seed = artifact(0x1000, 0xd503_201f);
    writer_a.store_artifact(seed.clone());
    writer_a.flush();
    writer_b.flush();

    // 模拟 Android 清空 code_cache：两路活写者持有的旧 lock FD 均指向已 unlink 的 inode。
    fs::remove_dir_all(directory.group(target)).unwrap();

    let mut packages_a = Vec::new();
    let mut packages_b = Vec::new();
    for index in 0..24u32 {
        packages_a.push(artifact(0x1000, 0x9100_0000 | ((index + 1) << 10)));
        packages_b.push(artifact(0x1000, 0x9100_0000 | ((index + 100) << 10)));
    }
    let a = Arc::clone(&writer_a);
    let b = Arc::clone(&writer_b);
    let pa = packages_a.clone();
    let pb = packages_b.clone();
    let t1 = std::thread::spawn(move || {
        for pkg in pa {
            a.store_artifact(pkg);
        }
        a.flush();
    });
    let t2 = std::thread::spawn(move || {
        for pkg in pb {
            b.store_artifact(pkg);
        }
        b.flush();
    });
    t1.join().unwrap();
    t2.join().unwrap();

    let fresh = Cache::start(target, directory.path()).unwrap();
    fresh.flush();
    assert_eq!(fresh.len(), packages_a.len() + packages_b.len());
    for pkg in packages_a.iter().chain(packages_b.iter()) {
        assert!(hit(&fresh, pkg).is_some());
    }
}

#[test]
fn folded_reads_are_never_stored_or_served_from_cache() {
    let directory = Directory::new();
    let target = target();
    let cache = Cache::start(target, directory.path()).unwrap();
    let plain = artifact(0x1000, 0xd503_201f);

    let data_reads = Reads::new(vec![(0x4000, Arc::from(&[1u8, 2, 3, 4][..]))], None).unwrap();
    let bridge_reads = Reads::new(
        Vec::new(),
        Some(Bridge {
            pc: 0x1000,
            target: 0x8000,
            continuation: 0x1004,
        }),
    )
    .unwrap();
    for reads in [data_reads, bridge_reads] {
        let with_reads = plain.source().clone().with_reads(reads);
        let compiled = Compiler::compile(with_reads.clone(), target).unwrap();
        cache.store_artifact(compiled);
        cache.flush();
        assert_eq!(cache.len(), 0);
        assert!(lookup(&cache, 0x1000, &with_reads, &[]).is_none());
    }

    // 即使普通代码版本已落盘，带 reads/bridge 的请求也不得误命中。
    cache.store_artifact(plain.clone());
    cache.flush();
    assert_eq!(cache.len(), 1);
    assert!(hit(&cache, &plain).is_some());
    let with_data = plain
        .source()
        .clone()
        .with_reads(Reads::new(vec![(0x4000, Arc::from(&[9u8; 4][..]))], None).unwrap());
    let with_bridge = plain.source().clone().with_reads(
        Reads::new(
            Vec::new(),
            Some(Bridge {
                pc: 0x1000,
                target: 0x8000,
                continuation: 0x1004,
            }),
        )
        .unwrap(),
    );
    assert!(lookup(&cache, 0x1000, &with_data, &[]).is_none());
    assert!(lookup(&cache, 0x1000, &with_bridge, &[]).is_none());
}

#[test]
fn x64_atomic_resumes_survive_cache_rebase_and_publish() {
    let directory = Directory::new();
    let target = target().with_x64_address_width(X64AddressWidth::Bits48);
    let mut bytes = vec![0x90; MIN_INSTRUCTIONS];
    bytes.extend_from_slice(&[0xf0, 0x48, 0x0f, 0xc1, 0x08, 0xc3]);
    let compiled = Compiler::compile(
        Source::new(Isa::X64, 0x1000, bytes.clone()).unwrap(),
        target,
    )
    .unwrap();
    assert!(!compiled.atomic_resumes().is_empty());
    {
        let cache = Cache::start(target, directory.path()).unwrap();
        cache.store_artifact(compiled.clone());
        cache.flush();
        assert_eq!(cache.len(), 1);
    }
    let cache = Cache::start(target, directory.path()).unwrap();
    cache.flush();
    let shifted_source = Source::new(Isa::X64, 0x9000, bytes).unwrap();
    let loaded = lookup(&cache, 0x9000, &shifted_source, &[])
        .expect("x64 atomic artifact should hit persistent cache and rebase");
    assert_eq!(loaded.atomic_resumes.len(), compiled.atomic_resumes().len());
    let mut arena = crate::runtime::Arena::new(65536).unwrap();
    let executable = arena.publish_materialized(&loaded).unwrap();
    for &(orig_pc, orig_off) in compiled.atomic_resumes() {
        assert_eq!(executable.atomic_resume(orig_pc + 0x8000), Some(orig_off));
    }
    let recovery = executable.decode_recovery().unwrap();
    assert!(recovery.layouts().iter().any(|layout| {
        layout
            .complete_atomic
            .as_deref()
            .is_some_and(|atomic| atomic.pc >= 0x9000 && atomic.next_pc > atomic.pc)
    }));
}

#[test]
fn safe_artifacts_rebase_and_execute_but_address_dependent_ones_do_not() {
    let directory = Directory::new();
    let target = target();
    let original = artifact(0x1000, 0xd503_201f);
    let cache = Cache::start(target, directory.path()).unwrap();
    cache.store_artifact(original.clone());
    cache.flush();
    let mut words = vec![0xd503_201fu32; MIN_INSTRUCTIONS];
    words.push(0xd65f_03c0);
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let source = Source::new(Isa::A64, 0x9000, bytes).unwrap();
    let rebased = lookup(&cache, 0x9000, &source, &[]).unwrap();
    assert_eq!(rebased.entry, 0x9000);
    assert_eq!(rebased.code, original.code());
    let table = RecoveryTable::decode(rebased.entry, &rebased.recovery).unwrap();
    assert!(
        table
            .state_points()
            .iter()
            .all(|point| !matches!(point.pc, crate::recovery::Pc::Guest(pc) if pc < 0x9000))
    );
    crate::runtime::tests::assert_cached_return(&rebased);

    let mut words = vec![0xd503_201fu32; MIN_INSTRUCTIONS];
    words.push(0x1400_0400);
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let dependent = Compiler::compile(
        Source::new(Isa::A64, 0x1000, bytes.clone()).unwrap(),
        target,
    )
    .unwrap();
    cache.store_artifact(dependent.clone());
    cache.flush();
    let source = Source::new(Isa::A64, 0x9000, bytes).unwrap();
    let rebased = lookup(&cache, 0x9000, &source, &[]).unwrap();
    let tail_pc = 0x9000 + (MIN_INSTRUCTIONS as u64) * 4;
    assert_eq!(rebased.entry, 0x9000);
    assert_ne!(rebased.code, dependent.code());
    crate::runtime::tests::assert_cached_jump(&rebased, tail_pc + 0x1000);

    let mut words = vec![0xd503_201fu32; MIN_INSTRUCTIONS];
    words.push(0x9400_0400);
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let dependent = Compiler::compile(
        Source::new(Isa::A64, 0x1000, bytes.clone()).unwrap(),
        target,
    )
    .unwrap();
    cache.store_artifact(dependent);
    cache.flush();
    let source = Source::new(Isa::A64, 0x9000, bytes).unwrap();
    let rebased = lookup(&cache, 0x9000, &source, &[]).unwrap();
    crate::runtime::tests::assert_cached_call(&rebased, tail_pc + 0x1000, tail_pc + 4);

    let mut words = vec![0xd503_201fu32; MIN_INSTRUCTIONS];
    words.push(0x5800_0040);
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let dependent = Compiler::compile(
        Source::new(Isa::A64, 0x1000, bytes.clone()).unwrap(),
        target,
    )
    .unwrap();
    cache.store_artifact(dependent);
    cache.flush();
    let source = Source::new(Isa::A64, 0x9000, bytes).unwrap();
    let rebased = lookup(&cache, 0x9000, &source, &[]).unwrap();
    assert_eq!(rebased.entry, 0x9000);
    crate::runtime::tests::assert_cached_load(&rebased, tail_pc + 8, 0x1122_3344_5566_7788);

    for (word, expected) in [(0x1000_0080, 0x9010), (0xb000_0000, 0xa000)] {
        let mut words = vec![word];
        words.extend([0xd503_201f; MIN_INSTRUCTIONS - 1]);
        words.push(0xd65f_03c0);
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let dependent = Compiler::compile(
            Source::new(Isa::A64, 0x1000, bytes.clone()).unwrap(),
            target,
        )
        .unwrap();
        cache.store_artifact(dependent);
        cache.flush();
        let source = Source::new(Isa::A64, 0x9000, bytes).unwrap();
        let rebased = lookup(&cache, 0x9000, &source, &[]).unwrap();
        crate::runtime::tests::assert_cached_return_value(&rebased, expected);
    }

    let mut words = vec![0xd503_201f; 6];
    words.extend([
        0x3500_0060,
        0xd65f_03c0,
        0xd503_201f,
        0x97ff_fffe,
        0xd400_0001,
    ]);
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let source = Source::new(Isa::A64, 0x1000, bytes.clone()).unwrap();
    let crate::frontend::Scan::Complete(block) =
        crate::frontend::Block::scan(0x1000, source, target.guest_a64()).unwrap()
    else {
        panic!("complete local call region");
    };
    let dependent = Compiler::compile_block(block, target).unwrap();
    assert!(dependent.instruction_count() >= MIN_INSTRUCTIONS);
    let records = cache.len();
    cache.store_artifact(dependent.clone());
    cache.flush();
    assert_eq!(cache.len(), records + 1);
    let source = Source::new(Isa::A64, 0x9000, bytes).unwrap();
    let crate::frontend::Scan::Complete(block) =
        crate::frontend::Block::scan(0x9000, source, target.guest_a64()).unwrap()
    else {
        panic!("complete rebased local call region");
    };
    assert_eq!(
        Cache::key(dependent.entry(), dependent.source(), dependent.deferred()),
        Cache::key(block.entry(), block.source(), block.deferred())
    );
    let cached = lookup(&cache, block.entry(), block.source(), block.deferred())
        .expect("local call region remains in the persistent index");
    crate::runtime::tests::assert_cached_local_return(&cached, 0x902c);

    let target = target.with_x64_address_width(X64AddressWidth::Bits48);
    let cache = Cache::start(target, directory.path()).unwrap();
    let mut bytes = vec![0x90; MIN_INSTRUCTIONS];
    let x64_ret = 0x9000 + MIN_INSTRUCTIONS as u64 + 5;
    let disp = i32::try_from(0xa000u64 - x64_ret).expect("x64 call disp");
    bytes.push(0xe8);
    bytes.extend_from_slice(&disp.to_le_bytes());
    let dependent = Compiler::compile(
        Source::new(Isa::X64, 0x1000, bytes.clone()).unwrap(),
        target,
    )
    .unwrap();
    cache.store_artifact(dependent);
    cache.flush();
    let source = Source::new(Isa::X64, 0x9000, bytes).unwrap();
    let rebased = lookup(&cache, 0x9000, &source, &[]).unwrap();
    crate::runtime::tests::assert_cached_x64_call(&rebased, 0xa000, x64_ret);

    let mut bytes = vec![0x90; MIN_INSTRUCTIONS];
    bytes.extend_from_slice(&[0xa1, 0x00, 0x10, 0, 0, 0, 0, 0, 0]);
    let dependent = Compiler::compile(
        Source::new(Isa::X64, 0x1000, bytes.clone()).unwrap(),
        target,
    )
    .unwrap();
    cache.store_artifact(dependent);
    cache.flush();
    let source = Source::new(Isa::X64, 0x9000, bytes).unwrap();
    assert!(lookup(&cache, 0x9000, &source, &[]).is_none());
}

#[test]
fn promote_passes_compressed_payload_byte_for_byte() {
    let directory = Directory::new();
    let target = target();
    let budget = Budget {
        bytes: Budget::DEFAULT.bytes,
        packages: 4,
    };
    let cache = Cache::start_with(target, directory.path(), budget).unwrap();
    let [a, b, c, d] =
        [0x9100_0400, 0x9100_0800, 0x9100_0c00, 0x9100_1000].map(|word| artifact(0x1000, word));
    for pkg in [&a, &b, &c, &d] {
        cache.store_artifact(pkg.clone());
        cache.flush();
    }
    let gen1_data = fs::read(Generation::path(&directory.group(target), 1, "data")).unwrap();
    let len_a = u32::from_le_bytes(gen1_data[4..8].try_into().unwrap()) as usize;
    let payload_gen1 = gen1_data[HEADER_BYTES..HEADER_BYTES + len_a].to_vec();
    assert_eq!(payload_gen1[16], CODEC_ZSTD_DICT);

    assert!(hit(&cache, &a).is_some());
    cache.flush();
    let gen3_data = fs::read(Generation::path(&directory.group(target), 3, "data")).unwrap();
    let len_promoted = u32::from_le_bytes(gen3_data[4..8].try_into().unwrap()) as usize;
    assert_eq!(
        &gen3_data[HEADER_BYTES..HEADER_BYTES + len_promoted],
        payload_gen1.as_slice()
    );
}

#[test]
fn bucket_probe_collision_does_not_trigger_generation_rotation() {
    let directory = Directory::new();
    let target = target();
    let budget = Budget {
        bytes: Budget::DEFAULT.bytes,
        packages: 512,
    };
    let cache = Cache::start_with(target, directory.path(), budget).unwrap();

    // 先写入一个不同前缀的常规块，确认它不会因另一个桶的 64 探测碰撞而被轮换淘汰。
    let unrelated = artifact(0x1000, 0x9100_0400);
    cache.store_artifact(unrelated.clone());

    // 构造 66 个共享完全相同前 16 字节（相同 fast_key）但第 5 条指令不同的块，迫使单桶探测溢出。
    let mut colliding = Vec::with_capacity(66);
    for index in 0..66u32 {
        let mut words = vec![0xd503_201fu32; 4];
        words.push(0x9100_0000 | ((index + 1) << 10));
        words.push(0xd65f_03c0);
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let pkg = Compiler::compile(Source::new(Isa::A64, 0x2000, bytes).unwrap(), target).unwrap();
        colliding.push(pkg);
    }
    let shared_fast_key = Cache::fast_key_for_source(colliding[0].entry(), colliding[0].source());
    for pkg in &colliding {
        assert_eq!(
            Cache::fast_key_for_source(pkg.entry(), pkg.source()),
            shared_fast_key
        );
        cache.store_artifact(pkg.clone());
    }
    cache.flush();

    // 不得触发第 2 代轮换；常规块和前 64 个碰撞块仍全部保留在第 1 代中。
    assert!(
        !Generation::path(&directory.group(target), 2, "data").exists(),
        "64-probe bucket collision must not rotate the generation"
    );
    assert!(hit(&cache, &unrelated).is_some());
    assert_eq!(
        colliding
            .iter()
            .filter(|pkg| hit(&cache, pkg).is_some())
            .count(),
        64
    );
}
