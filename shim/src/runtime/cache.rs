//! Artifact 的后台持久缓存；执行线程只访问有界内存索引，不等待 SQLite。
#![forbid(unsafe_code)]

mod storage;

use crate::{backend::Artifact, source::Source, target::Target};
use std::{
    collections::{BTreeMap, VecDeque},
    io,
    sync::{Arc, Mutex, mpsc},
    thread::JoinHandle,
};

const PREPARED_RECORDS: usize = 4096;
const PREPARED_BYTES: usize = 32 << 20;
const PENDING_COMMANDS: usize = 64;
const MIN_INSTRUCTIONS: usize = 8;

enum Command {
    Store(String, Arc<Artifact>),
    Touch(String),
    #[cfg(test)]
    Flush(mpsc::SyncSender<()>),
    Stop,
}

#[derive(Default)]
struct Index {
    entries: BTreeMap<String, (Arc<Artifact>, usize)>,
    order: VecDeque<String>,
    bytes: usize,
}

impl Index {
    fn insert(&mut self, key: String, artifact: Arc<Artifact>, bytes: usize) {
        self.remove(&key);
        self.order.push_back(key.clone());
        self.entries.insert(key, (artifact, bytes));
        self.bytes += bytes;
        while self.entries.len() > PREPARED_RECORDS || self.bytes > PREPARED_BYTES {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.remove(&oldest);
        }
    }

    fn remove(&mut self, key: &str) {
        if let Some((_, bytes)) = self.entries.remove(key) {
            self.bytes -= bytes;
            self.order.retain(|current| current != key);
        }
    }

    fn touch(&mut self, key: &str) {
        if self.entries.contains_key(key) {
            self.order.retain(|current| current != key);
            self.order.push_back(key.to_owned());
        }
    }
}

pub(crate) struct Cache {
    index: Arc<Mutex<Index>>,
    sender: mpsc::SyncSender<Command>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl Cache {
    fn group(target: Target) -> String {
        let target_bytes = postcard::to_stdvec(&target).expect("cache target serialization");
        format!(
            "{:032x}",
            xxhash_rust::xxh3::xxh3_128(
                format!("{}:{target_bytes:02x?}", env!("SHIM_COMPILER_FINGERPRINT")).as_bytes(),
            )
        )
    }

    pub(super) fn start(data_dir: std::path::PathBuf, target: Target) -> io::Result<Self> {
        let group = Self::group(target);
        let index = Arc::new(Mutex::new(Index::default()));
        let (sender, receiver) = mpsc::sync_channel(PENDING_COMMANDS);
        let shared = Arc::clone(&index);
        let join = std::thread::Builder::new()
            .name("shim-cache".into())
            .spawn(move || Self::run(group, target, data_dir, shared, receiver))?;
        Ok(Self {
            index,
            sender,
            join: Mutex::new(Some(join)),
        })
    }

    fn key(entry: u64, source: &Source, deferred: &[u64]) -> String {
        let identity = Artifact::identity(entry, source, deferred).expect("cache identity");
        let bytes = postcard::to_stdvec(&identity).expect("cache key serialization");
        format!("{:032x}", xxhash_rust::xxh3::xxh3_128(&bytes))
    }

    pub(super) fn candidate(
        &self,
        entry: u64,
        source: &Source,
        deferred: &[u64],
    ) -> Option<Arc<Artifact>> {
        if source.execution_entry().is_some() {
            return None;
        }
        let key = Self::key(entry, source, deferred);
        let artifact = {
            let mut index = self.index.try_lock().ok()?;
            let artifact = index.entries.get(&key)?.0.clone();
            index.touch(&key);
            artifact
        };
        let artifact = if artifact.entry() == entry
            && artifact.source() == source
            && artifact.deferred() == deferred
        {
            artifact
        } else {
            Arc::new(artifact.rebase_to(entry, source.clone(), deferred.to_vec())?)
        };
        log::debug!(
            "persistent cache hit: isa={:?} entry={entry:#x}",
            source.isa()
        );
        self.sender.try_send(Command::Touch(key)).ok();
        Some(artifact)
    }

    pub(super) fn store(&self, artifact: Arc<Artifact>) {
        if artifact.source().execution_entry().is_some()
            || artifact.instruction_count() < MIN_INSTRUCTIONS
        {
            return;
        }
        self.sender
            .try_send(Command::Store(
                Self::key(artifact.entry(), artifact.source(), artifact.deferred()),
                artifact,
            ))
            .ok();
    }

    fn run(
        group: String,
        target: Target,
        data_dir: std::path::PathBuf,
        index: Arc<Mutex<Index>>,
        receiver: mpsc::Receiver<Command>,
    ) {
        let mut storage = match storage::Storage::open(data_dir) {
            Ok(storage) => Some(storage),
            Err(error) => {
                log::debug!("persistent cache open skipped: {error}");
                None
            }
        };
        if let Some(storage) = &mut storage
            && let Err(error) =
                storage.load(&group, |key, bytes| match Artifact::decode(bytes, target) {
                    Ok(artifact)
                        if Self::key(artifact.entry(), artifact.source(), artifact.deferred())
                            == key =>
                    {
                        if let Ok(mut index) = index.lock() {
                            index.insert(key, Arc::new(artifact), bytes.len());
                        }
                        true
                    }
                    _ => false,
                })
        {
            log::debug!("persistent cache load skipped: {error}");
        }
        while let Ok(command) = receiver.recv() {
            match command {
                Command::Store(key, artifact) => match artifact.encode() {
                    Ok(bytes) => {
                        if let Some(storage) = &mut storage
                            && let Err(error) = storage.store(&group, &key, &bytes)
                        {
                            log::debug!("persistent cache store skipped: {error}");
                        }
                        if let Ok(mut index) = index.lock() {
                            index.insert(key, artifact, bytes.len());
                        }
                    }
                    Err(error) => log::debug!("persistent cache encode skipped: {error}"),
                },
                Command::Touch(key) => {
                    if let Some(storage) = &mut storage {
                        let _ = storage.touch(&group, &key);
                    }
                }
                #[cfg(test)]
                Command::Flush(done) => {
                    let _ = done.send(());
                }
                Command::Stop => break,
            }
        }
    }

    #[cfg(test)]
    pub(super) fn flush(&self) {
        let (sender, receiver) = mpsc::sync_channel(0);
        if self.sender.send(Command::Flush(sender)).is_ok() {
            let _ = receiver.recv();
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.index.lock().expect("cache index").entries.len()
    }
}

impl Drop for Cache {
    fn drop(&mut self) {
        let _ = self.sender.send(Command::Stop);
        if let Some(join) = self.join.lock().expect("cache worker").take() {
            let _ = join.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{backend::Compiler, source::Isa, target::A64Features};
    use std::path::{Path, PathBuf};

    struct Directory(PathBuf);

    impl Directory {
        fn new() -> Self {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            Self(std::env::temp_dir().join(format!(
                "shim-persistent-cache-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            )))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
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
        let directory = Directory::new();
        let target = target();
        let original = artifact(0x1000, 0xd503_201f);
        {
            let cache = Cache::start(directory.path().to_owned(), target).unwrap();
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
            let cache = Cache::start(directory.path().to_owned(), target).unwrap();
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
        let cache = Cache::start(directory.path().to_owned(), other_target).unwrap();
        cache.flush();
        assert!(
            cache
                .candidate(original.entry(), original.source(), original.deferred())
                .is_none()
        );
    }

    #[test]
    fn safe_artifacts_rebase_and_execute_but_address_dependent_ones_do_not() {
        let directory = Directory::new();
        let target = target();
        let original = artifact(0x1000, 0xd503_201f);
        let cache = Cache::start(directory.path().to_owned(), target).unwrap();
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
            rebased.state_points().iter().all(|point| {
                !matches!(point.pc, crate::recovery::Pc::Guest(pc) if pc < 0x9000)
            })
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
        let directory = Directory::new();
        std::fs::create_dir_all(directory.path()).unwrap();
        let blocked = directory.path().join("not-a-directory");
        std::fs::write(&blocked, b"file").unwrap();
        let cache = Cache::start(blocked, target()).unwrap();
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
        let directory = Directory::new();
        let target = target();
        let corrupt = artifact(0x1000, 0xd503_201f);
        let valid = artifact(0x2000, 0xd503_203f);
        let corrupt_key = Cache::key(corrupt.entry(), corrupt.source(), corrupt.deferred());
        {
            let cache = Cache::start(directory.path().to_owned(), target).unwrap();
            cache.store(Arc::clone(&corrupt));
            cache.store(Arc::clone(&valid));
            cache.flush();
        }
        let path = directory.path().join("databases/cache.db");
        let connection = rusqlite::Connection::open(path).unwrap();
        let mut payload = corrupt.encode().unwrap();
        *payload.last_mut().unwrap() ^= 0x80;
        connection
            .execute(
                "UPDATE packages SET payload=?1 WHERE group_key=?2 AND content_key=?3",
                rusqlite::params![payload, Cache::group(target), corrupt_key],
            )
            .unwrap();
        drop(connection);
        {
            let cache = Cache::start(directory.path().to_owned(), target).unwrap();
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
        let connection =
            rusqlite::Connection::open(directory.path().join("databases/cache.db")).unwrap();
        let remaining: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM packages WHERE content_key=?1",
                [corrupt_key],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(remaining, 0);
    }
}
