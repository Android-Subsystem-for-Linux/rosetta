use super::*;
use crate::{backend::Compiler, source::Isa, target::A64Features};
use std::sync::atomic::{AtomicI64, Ordering};

#[derive(Default)]
pub(in crate::runtime) struct TestStore {
    next_id: AtomicI64,
    rows: Mutex<Vec<(String, CachedArtifact)>>,
    unavailable: bool,
}

impl TestStore {
    fn check_available(&self) -> Result<(), ArtifactCacheError> {
        if self.unavailable {
            return Err(ArtifactCacheError::Storage {
                detail: "test storage unavailable".into(),
            });
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl ArtifactCacheStore for TestStore {
    async fn load(
        &self,
        group: String,
        after_id: i64,
        through_id: Option<i64>,
    ) -> Result<ArtifactCachePage, ArtifactCacheError> {
        self.check_available()?;
        let rows = self.rows.lock().unwrap();
        let through_id = through_id.unwrap_or_else(|| rows.last().map_or(0, |(_, row)| row.id));
        let artifacts = rows
            .iter()
            .filter(|(owner, row)| *owner == group && row.id > after_id && row.id <= through_id)
            .take(1)
            .map(|(_, row)| CachedArtifact {
                id: row.id,
                key: row.key.clone(),
                payload: row.payload.clone(),
            })
            .collect();
        Ok(ArtifactCachePage {
            through_id,
            artifacts,
        })
    }

    async fn store(
        &self,
        group: String,
        key: String,
        payload: Vec<u8>,
    ) -> Result<(), ArtifactCacheError> {
        self.check_available()?;
        let mut rows = self.rows.lock().unwrap();
        rows.retain(|(owner, row)| *owner != group || row.key != key);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        rows.push((group, CachedArtifact { id, key, payload }));
        Ok(())
    }

    async fn touch(&self, _: String, _: String) -> Result<(), ArtifactCacheError> {
        self.check_available()
    }

    async fn remove(&self, ids: Vec<i64>) -> Result<(), ArtifactCacheError> {
        self.rows
            .lock()
            .unwrap()
            .retain(|(_, row)| !ids.contains(&row.id));
        Ok(())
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

#[test]
fn packages_survive_reconstruction_and_require_the_complete_key() {
    let storage = Arc::new(TestStore::default());
    let target = target();
    let original = artifact(0x1000, 0xd503_201f);
    {
        let cache = Cache::start(target, Some(storage.clone())).unwrap();
        cache.store(Arc::clone(&original));
        cache.flush();
        assert_eq!(cache.len(), 1);
        assert_eq!(
            cache
                .candidate(original.entry(), original.source(), original.deferred())
                .unwrap()
                .encode()
                .unwrap(),
            original.encode().unwrap()
        );
    }
    {
        let cache = Cache::start(target, Some(storage.clone())).unwrap();
        cache.flush();
        let loaded = cache
            .candidate(original.entry(), original.source(), original.deferred())
            .expect("the reconstructed index contains the stored package");
        assert_eq!(loaded.encode().unwrap(), original.encode().unwrap());
        crate::runtime::tests::assert_cached_return(loaded);
        let other = artifact(0x2000, 0xd503_201f);
        let rebased = cache
            .candidate(other.entry(), other.source(), other.deferred())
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
    let cache = Cache::start(other_target, Some(storage)).unwrap();
    cache.flush();
    assert!(
        cache
            .candidate(original.entry(), original.source(), original.deferred())
            .is_none()
    );
}

#[test]
fn safe_artifacts_rebase_and_execute_but_address_dependent_ones_do_not() {
    let storage = Arc::new(TestStore::default());
    let target = target();
    let original = artifact(0x1000, 0xd503_201f);
    let cache = Cache::start(target, Some(storage.clone())).unwrap();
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

#[test]
fn prepared_index_enforces_byte_and_record_budgets_with_lru_order() {
    let artifact = artifact(0x1000, 0xd503_201f);
    let mut index = Index::default();
    index.insert("old".into(), Arc::clone(&artifact), PREPARED_BYTES);
    index.insert("new".into(), Arc::clone(&artifact), 1);
    assert!(!index.entries.contains_key("old"));
    assert!(index.entries.contains_key("new"));
    assert_eq!(index.bytes, 1);

    let mut index = Index::default();
    for key in 0..PREPARED_RECORDS {
        index.insert(key.to_string(), Arc::clone(&artifact), 0);
    }
    index.touch("0");
    index.insert(PREPARED_RECORDS.to_string(), artifact, 0);
    assert_eq!(index.entries.len(), PREPARED_RECORDS);
    assert!(index.entries.contains_key("0"));
    assert!(!index.entries.contains_key("1"));
    assert!(index.entries.contains_key(&PREPARED_RECORDS.to_string()));
}

#[test]
fn unavailable_storage_keeps_memory_reuse_and_stops_cleanly() {
    let storage = TestStore {
        unavailable: true,
        ..TestStore::default()
    };
    let cache = Cache::start(target(), Some(Arc::new(storage))).unwrap();
    let artifact = artifact(0x1000, 0xd503_201f);
    cache.store(Arc::clone(&artifact));
    cache.flush();
    assert_eq!(cache.len(), 1);
    assert_eq!(
        cache
            .candidate(artifact.entry(), artifact.source(), artifact.deferred())
            .unwrap()
            .encode()
            .unwrap(),
        artifact.encode().unwrap()
    );
}

#[test]
fn a_corrupt_package_is_deleted_without_discarding_valid_packages() {
    let storage = Arc::new(TestStore::default());
    let target = target();
    let corrupt = artifact(0x1000, 0xd503_201f);
    let valid = artifact(0x2000, 0xd503_203f);
    let corrupt_key = Cache::key(corrupt.entry(), corrupt.source(), corrupt.deferred());
    {
        let cache = Cache::start(target, Some(storage.clone())).unwrap();
        cache.store(Arc::clone(&corrupt));
        cache.store(Arc::clone(&valid));
        cache.flush();
    }
    let mut payload = corrupt.encode().unwrap();
    *payload.last_mut().unwrap() ^= 0x80;
    block_on(storage.store(Cache::group(target), corrupt_key.clone(), payload)).unwrap();
    {
        let cache = Cache::start(target, Some(storage.clone())).unwrap();
        cache.flush();
        assert!(
            cache
                .candidate(corrupt.entry(), corrupt.source(), corrupt.deferred())
                .is_none()
        );
        assert!(
            cache
                .candidate(valid.entry(), valid.source(), valid.deferred())
                .is_some()
        );
    }
    let page = block_on(storage.load(Cache::group(target), 0, None)).unwrap();
    assert_eq!(page.artifacts.len(), 1);
    assert_ne!(page.artifacts[0].key, corrupt_key);
}
