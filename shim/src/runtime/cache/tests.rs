use super::*;
use crate::{backend::Compiler, source::Isa, target::A64Features};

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

fn artifact(pc: u64, fill: u32) -> Arc<Artifact> {
    let mut words = vec![fill; MIN_INSTRUCTIONS];
    words.push(0xd65f_03c0);
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    Arc::new(Compiler::compile(Source::new(Isa::A64, pc, bytes).unwrap(), target()).unwrap())
}

fn hit(cache: &Cache, artifact: &Artifact) -> Option<Arc<Artifact>> {
    cache.candidate(artifact.entry(), artifact.source(), artifact.deferred())
}

#[test]
fn packages_survive_reconstruction_and_require_the_complete_key() {
    let directory = Directory::new();
    let target = target();
    let original = artifact(0x1000, 0xd503_201f);
    {
        let cache = Cache::start(target, directory.path()).unwrap();
        cache.store(Arc::clone(&original));
        cache.flush();
        assert_eq!(cache.len(), 1);
        assert_eq!(
            hit(&cache, &original).unwrap().encode().unwrap(),
            original.encode().unwrap()
        );
    }
    {
        let cache = Cache::start(target, directory.path()).unwrap();
        cache.flush();
        let loaded = hit(&cache, &original).expect("a new process finds the stored package");
        assert_eq!(loaded.encode().unwrap(), original.encode().unwrap());
        crate::runtime::tests::assert_cached_return(loaded);
        let other = artifact(0x2000, 0xd503_201f);
        let rebased = hit(&cache, &other)
            .expect("the same address-independent source can move to another page");
        assert_eq!(rebased.entry(), 0x2000);
        assert!(
            cache
                .candidate(original.entry(), original.source(), &[original.entry() + 4])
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
fn a_package_published_by_another_process_is_found_on_the_next_miss() {
    let directory = Directory::new();
    let target = target();
    let reader = Cache::start(target, directory.path()).unwrap();
    reader.flush();
    let published = artifact(0x1000, 0xd503_201f);
    let writer = Cache::start(target, directory.path()).unwrap();
    writer.store(Arc::clone(&published));
    writer.flush();
    assert!(hit(&reader, &published).is_some());

    // 写者在索引项中途崩溃：读者忽略半项，下一个写者把它截掉。
    let index = Generation::path(&directory.group(target), 1, "index");
    let mut torn = fs::read(&index).unwrap();
    torn.extend_from_slice(&[0xff; 10]);
    fs::write(&index, &torn).unwrap();
    let next = artifact(0x2000, 0xd503_203f);
    writer.store(Arc::clone(&next));
    writer.flush();
    assert_eq!(fs::metadata(&index).unwrap().len(), 2 * ENTRY_BYTES as u64);
    assert!(hit(&reader, &next).is_some());
    assert!(hit(&reader, &published).is_some());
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
        cache.store(Arc::clone(package));
        cache.flush();
    }
    // 第 1 代 {a, b}，第 2 代 {c, d}。命中 a 把它复制到当前代，当前代已满，轮换到
    // 第 3 代并删除第 1 代。
    assert!(hit(&cache, &a).is_some());
    cache.flush();
    assert!(!Generation::path(&directory.group(target), 1, "data").exists());
    assert!(hit(&cache, &b).is_none());
    for package in [&a, &c, &d] {
        assert!(hit(&cache, package).is_some());
    }
    assert_eq!(cache.len(), 3);
}

#[test]
fn a_corrupt_package_is_a_miss_without_discarding_valid_packages() {
    let directory = Directory::new();
    let target = target();
    let corrupt = artifact(0x1000, 0xd503_201f);
    let valid = artifact(0x2000, 0xd503_203f);
    {
        let cache = Cache::start(target, directory.path()).unwrap();
        cache.store(Arc::clone(&corrupt));
        cache.store(Arc::clone(&valid));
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
    cache.store(Arc::clone(&package));
    cache.flush();
    assert!(hit(&cache, &package).is_none());
}

#[test]
fn a_cleared_directory_is_recreated_by_the_next_writer() {
    let directory = Directory::new();
    let target = target();
    let cache = Cache::start(target, directory.path()).unwrap();
    let first = artifact(0x1000, 0xd503_201f);
    cache.store(Arc::clone(&first));
    cache.flush();
    fs::remove_dir_all(directory.group(target)).unwrap();
    let second = artifact(0x2000, 0xd503_203f);
    cache.store(Arc::clone(&second));
    cache.flush();
    let fresh = Cache::start(target, directory.path()).unwrap();
    fresh.flush();
    assert!(hit(&fresh, &second).is_some());
    assert!(hit(&fresh, &first).is_none());
}

#[test]
fn safe_artifacts_rebase_and_execute_but_address_dependent_ones_do_not() {
    let directory = Directory::new();
    let target = target();
    let original = artifact(0x1000, 0xd503_201f);
    let cache = Cache::start(target, directory.path()).unwrap();
    cache.store(Arc::clone(&original));
    cache.flush();
    let mut words = vec![0xd503_201fu32; MIN_INSTRUCTIONS];
    words.push(0xd65f_03c0);
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let source = Source::new(Isa::A64, 0x9000, bytes).unwrap();
    let rebased = cache.candidate(0x9000, &source, &[]).unwrap();
    assert_eq!(rebased.entry(), 0x9000);
    assert_eq!(rebased.code(), original.code());
    assert!(
        rebased
            .state_points()
            .iter()
            .all(|point| { !matches!(point.pc, crate::recovery::Pc::Guest(pc) if pc < 0x9000) })
    );
    crate::runtime::tests::assert_cached_return(rebased);

    let mut words = vec![0xd503_201fu32; MIN_INSTRUCTIONS];
    words.push(0x1400_0400);
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let dependent = Arc::new(
        Compiler::compile(
            Source::new(Isa::A64, 0x1000, bytes.clone()).unwrap(),
            target,
        )
        .unwrap(),
    );
    cache.store(Arc::clone(&dependent));
    cache.flush();
    let source = Source::new(Isa::A64, 0x9000, bytes).unwrap();
    let rebased = cache.candidate(0x9000, &source, &[]).unwrap();
    assert_eq!(rebased.entry(), 0x9000);
    assert_ne!(rebased.code(), dependent.code());
    crate::runtime::tests::assert_cached_jump(rebased, 0xa020);

    let mut words = vec![0xd503_201fu32; MIN_INSTRUCTIONS];
    words.push(0x9400_0400);
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let dependent = Arc::new(
        Compiler::compile(
            Source::new(Isa::A64, 0x1000, bytes.clone()).unwrap(),
            target,
        )
        .unwrap(),
    );
    cache.store(dependent);
    cache.flush();
    let source = Source::new(Isa::A64, 0x9000, bytes).unwrap();
    let rebased = cache.candidate(0x9000, &source, &[]).unwrap();
    crate::runtime::tests::assert_cached_call(rebased, 0xa020, 0x9024);

    let mut words = vec![0xd503_201fu32; MIN_INSTRUCTIONS];
    words.push(0x5800_0040);
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let dependent = Arc::new(
        Compiler::compile(
            Source::new(Isa::A64, 0x1000, bytes.clone()).unwrap(),
            target,
        )
        .unwrap(),
    );
    cache.store(Arc::clone(&dependent));
    cache.flush();
    let source = Source::new(Isa::A64, 0x9000, bytes).unwrap();
    let rebased = cache.candidate(0x9000, &source, &[]).unwrap();
    assert_eq!(rebased.entry(), 0x9000);
    crate::runtime::tests::assert_cached_load(rebased, 0x9028, 0x1122_3344_5566_7788);

    for (word, expected) in [(0x1000_0080, 0x9010), (0xb000_0000, 0xa000)] {
        let mut words = vec![word];
        words.extend([0xd503_201f; MIN_INSTRUCTIONS - 1]);
        words.push(0xd65f_03c0);
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let dependent = Arc::new(
            Compiler::compile(
                Source::new(Isa::A64, 0x1000, bytes.clone()).unwrap(),
                target,
            )
            .unwrap(),
        );
        cache.store(dependent);
        cache.flush();
        let source = Source::new(Isa::A64, 0x9000, bytes).unwrap();
        let rebased = cache.candidate(0x9000, &source, &[]).unwrap();
        crate::runtime::tests::assert_cached_return_value(rebased, expected);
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
    let dependent = Arc::new(Compiler::compile_block(block, target).unwrap());
    assert!(dependent.instruction_count() >= MIN_INSTRUCTIONS);
    let records = cache.len();
    cache.store(Arc::clone(&dependent));
    cache.flush();
    assert_eq!(cache.len(), records + 1);
    let source = Source::new(Isa::A64, 0x9000, bytes).unwrap();
    let crate::frontend::Scan::Complete(block) =
        crate::frontend::Block::scan(0x9000, source, target.guest_a64()).unwrap()
    else {
        panic!("complete rebased local call region");
    };
    assert_eq!(
        Artifact::identity(dependent.entry(), dependent.source(), dependent.deferred()),
        Artifact::identity(block.entry(), block.source(), block.deferred())
    );
    let rebased = dependent
        .rebase_to(
            block.entry(),
            block.source().clone(),
            block.deferred().to_vec(),
        )
        .expect("local call region can rebase");
    let cached = cache
        .candidate(block.entry(), block.source(), block.deferred())
        .expect("local call region remains in the persistent index");
    assert_eq!(cached.encode().unwrap(), rebased.encode().unwrap());
    crate::runtime::tests::assert_cached_local_return(cached, 0x902c);

    let target = target.with_x64_address_width(crate::target::X64AddressWidth::Bits48);
    let cache = Cache::start(target, directory.path()).unwrap();
    let mut bytes = vec![0x90; MIN_INSTRUCTIONS];
    bytes.extend_from_slice(&[0xe8, 0xf3, 0x0f, 0, 0]);
    let dependent = Arc::new(
        Compiler::compile(
            Source::new(Isa::X64, 0x1000, bytes.clone()).unwrap(),
            target,
        )
        .unwrap(),
    );
    cache.store(dependent);
    cache.flush();
    let source = Source::new(Isa::X64, 0x9000, bytes).unwrap();
    let rebased = cache.candidate(0x9000, &source, &[]).unwrap();
    crate::runtime::tests::assert_cached_x64_call(rebased, 0xa000, 0x900d);

    let mut bytes = vec![0x90; MIN_INSTRUCTIONS];
    bytes.extend_from_slice(&[0xa1, 0x00, 0x10, 0, 0, 0, 0, 0, 0]);
    let dependent = Arc::new(
        Compiler::compile(
            Source::new(Isa::X64, 0x1000, bytes.clone()).unwrap(),
            target,
        )
        .unwrap(),
    );
    cache.store(dependent);
    cache.flush();
    let source = Source::new(Isa::X64, 0x9000, bytes).unwrap();
    assert!(cache.candidate(0x9000, &source, &[]).is_none());
}
