//! 后台准备 Artifact；执行线程只访问有界内存索引。
#![forbid(unsafe_code)]

#[cfg(test)]
pub(in crate::runtime) mod tests;

use crate::{backend::Artifact, source::Source, target::Target};
use futures_lite::future::block_on;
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

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum ArtifactCacheError {
    #[error("{detail}")]
    Storage { detail: String },
}

impl From<uniffi::UnexpectedUniFFICallbackError> for ArtifactCacheError {
    fn from(error: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::Storage {
            detail: error.to_string(),
        }
    }
}

#[derive(uniffi::Record)]
pub struct CachedArtifact {
    pub id: i64,
    pub key: String,
    pub payload: Vec<u8>,
}

#[derive(uniffi::Record)]
pub struct ArtifactCachePage {
    pub through_id: i64,
    pub artifacts: Vec<CachedArtifact>,
}

#[uniffi::export(foreign)]
#[async_trait::async_trait]
pub trait ArtifactCacheStore: Send + Sync {
    async fn load(
        &self,
        group: String,
        after_id: i64,
        through_id: Option<i64>,
    ) -> Result<ArtifactCachePage, ArtifactCacheError>;

    async fn store(
        &self,
        group: String,
        key: String,
        payload: Vec<u8>,
    ) -> Result<(), ArtifactCacheError>;

    async fn touch(&self, group: String, key: String) -> Result<(), ArtifactCacheError>;

    async fn remove(&self, ids: Vec<i64>) -> Result<(), ArtifactCacheError>;
}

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

    pub(super) fn start(
        target: Target,
        storage: Option<Arc<dyn ArtifactCacheStore>>,
    ) -> io::Result<Self> {
        let group = Self::group(target);
        let index = Arc::new(Mutex::new(Index::default()));
        let (sender, receiver) = mpsc::sync_channel(PENDING_COMMANDS);
        let shared = Arc::clone(&index);
        let join = std::thread::Builder::new()
            .name("shim-cache".into())
            .spawn(move || Self::run(group, target, storage, shared, receiver))?;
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
        storage: Option<Arc<dyn ArtifactCacheStore>>,
        index: Arc<Mutex<Index>>,
        receiver: mpsc::Receiver<Command>,
    ) {
        if let Some(storage) = &storage
            && let Err(error) = block_on(Self::load(storage.as_ref(), &group, target, &index))
        {
            log::debug!("persistent cache group={group} load skipped: {error}");
        }
        while let Ok(command) = receiver.recv() {
            match command {
                Command::Store(key, artifact) => match artifact.encode() {
                    Ok(bytes) => {
                        let len = bytes.len();
                        if let Some(storage) = &storage
                            && let Err(error) =
                                block_on(storage.store(group.clone(), key.clone(), bytes))
                        {
                            log::debug!(
                                "persistent cache group={group} key={key} store skipped: {error}"
                            );
                        }
                        if let Ok(mut index) = index.lock() {
                            index.insert(key, artifact, len);
                        }
                    }
                    Err(error) => log::debug!("persistent cache encode skipped: {error}"),
                },
                Command::Touch(key) => {
                    if let Some(storage) = &storage
                        && let Err(error) = block_on(storage.touch(group.clone(), key.clone()))
                    {
                        log::debug!(
                            "persistent cache group={group} key={key} touch skipped: {error}"
                        );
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

    async fn load(
        storage: &dyn ArtifactCacheStore,
        group: &str,
        target: Target,
        index: &Mutex<Index>,
    ) -> Result<(), ArtifactCacheError> {
        let mut after_id = 0;
        let mut through_id = None;
        loop {
            let page = storage.load(group.to_owned(), after_id, through_id).await?;
            if page.artifacts.is_empty() {
                return Ok(());
            }
            let mut invalid = Vec::new();
            for CachedArtifact { id, key, payload } in page.artifacts {
                after_id = id;
                match Artifact::decode(&payload, target) {
                    Ok(artifact)
                        if Self::key(artifact.entry(), artifact.source(), artifact.deferred())
                            == key =>
                    {
                        if let Ok(mut index) = index.lock() {
                            index.insert(key, Arc::new(artifact), payload.len());
                        }
                    }
                    _ => invalid.push(id),
                }
            }
            if !invalid.is_empty()
                && let Err(error) = storage.remove(invalid).await
            {
                log::debug!(
                    "persistent cache group={group} corrupt artifact removal skipped: {error}"
                );
            }
            if after_id >= page.through_id {
                return Ok(());
            }
            through_id = Some(page.through_id);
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
