//! 同一 App 的 executor 进程共享的持久翻译缓存：每组编译条件一个目录，按代追加。
//!
//! 读者只读索引建立进程内键表，命中时按偏移读取并校验单个包，释锁后原地重定位直通 L1；
//! 写者在后台线程批量拉取、锁外编码与压缩，再持校验过 inode 的目录锁批量追加。
#![forbid(unsafe_code)]

mod codec;
mod store;
#[cfg(test)]
pub(in crate::runtime) mod tests;

use self::{
    codec::{decode_envelope, encode_envelope},
    store::{Budget, MAX_PACKAGE, Store},
};
use crate::{
    backend::{Artifact, CachedPackage, MaterializedPackage},
    source::Source,
    target::Target,
};
use rustix::fs::{FlockOperation, flock};
use std::{
    fs::{self, File},
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread::JoinHandle,
};

const PENDING_COMMANDS: usize = 256;
const WRITE_BATCH_MAX: usize = 32;
const LOCK_REOPEN_LIMIT: usize = 8;
const MIN_INSTRUCTIONS: usize = 8;

enum Command {
    Store(u128, Box<CachedPackage>),
    /// 旧一代的命中原样复制到当前代，零解压零重压，相当于 LRU 的 touch。
    Promote(u128, Vec<u8>),
    #[cfg(test)]
    Flush(mpsc::SyncSender<()>),
    Stop,
}

enum PendingWrite {
    Store(u128, Box<CachedPackage>),
    Promote(u128, Vec<u8>),
}

enum BatchEnd {
    Continue,
    #[cfg(test)]
    Flush(mpsc::SyncSender<()>),
    Stop,
}

struct ActiveCache {
    target: Target,
    store: Arc<Mutex<Option<Store>>>,
    sender: mpsc::SyncSender<Command>,
    join: Mutex<Option<JoinHandle<()>>>,
}

pub(crate) struct Cache {
    active: Option<ActiveCache>,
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

    /// `directory` 为 None 时不使用持久缓存。目录在缓存线程里打开，attach 不等待。
    pub(super) fn start(target: Target, directory: Option<PathBuf>) -> io::Result<Self> {
        Self::start_with(target, directory, Budget::DEFAULT)
    }

    pub(super) fn start_with(
        target: Target,
        directory: Option<PathBuf>,
        budget: Budget,
    ) -> io::Result<Self> {
        let Some(directory) = directory else {
            return Ok(Self { active: None });
        };
        let store = Arc::new(Mutex::new(None));
        let (sender, receiver) = mpsc::sync_channel(PENDING_COMMANDS);
        let shared = Arc::clone(&store);
        let directory = directory.join(Self::group(target));
        let join = std::thread::Builder::new()
            .name("shim-cache".into())
            .spawn(move || Self::run(&directory, budget, &shared, &receiver))?;
        Ok(Self {
            active: Some(ActiveCache {
                target,
                store,
                sender,
                join: Mutex::new(Some(join)),
            }),
        })
    }

    pub(super) fn key(entry: u64, source: &Source, deferred: &[u64]) -> u128 {
        let identity = Artifact::identity(entry, source, deferred).expect("cache identity");
        let bytes = postcard::to_stdvec(&identity).expect("cache key serialization");
        xxhash_rust::xxh3::xxh3_128(&bytes)
    }

    /// 编译路径上的查询：只尝试取锁读盘，释锁后校验、解压并原地重定位，跳过恢复表解码直通 L1。
    pub(super) fn candidate(
        &self,
        key: u128,
        entry: u64,
        source: &Source,
        deferred: &[u64],
    ) -> Option<MaterializedPackage> {
        let active = self.active.as_ref()?;
        if source.execution_entry().is_some() || !source.reads().is_empty() {
            return None;
        }
        let (payload, old) = {
            let mut guard = active.store.try_lock().ok()?;
            let store = guard.as_mut()?;
            if let Some(found) = store.find(key) {
                found
            } else {
                // 其他 executor 可能刚发布了这个包。
                store.refresh().ok()?;
                store.find(key)?
            }
        };
        let package = decode_envelope(&payload).ok()?;
        let materialized = package
            .materialize(entry, source.clone(), deferred.to_vec(), active.target)
            .ok()?;
        if old {
            active.sender.try_send(Command::Promote(key, payload)).ok();
        }
        log::debug!(
            "persistent cache hit: isa={:?} entry={entry:#x}",
            source.isa()
        );
        Some(materialized)
    }

    /// 只有不少于 MIN_INSTRUCTIONS 条指令的产物写入缓存，更短的也不必查询。
    pub(super) fn holds(instruction_count: usize) -> bool {
        instruction_count >= MIN_INSTRUCTIONS
    }

    pub(super) fn store(
        &self,
        key: u128,
        source: &Source,
        instruction_count: usize,
        package: CachedPackage,
    ) {
        let Some(active) = &self.active else {
            return;
        };
        if source.execution_entry().is_some()
            || !source.reads().is_empty()
            || !Self::holds(instruction_count)
        {
            return;
        }
        active
            .sender
            .try_send(Command::Store(key, Box::new(package)))
            .ok();
    }

    #[cfg(test)]
    pub(super) fn store_artifact(&self, artifact: Artifact) {
        let key = Self::key(artifact.entry(), artifact.source(), artifact.deferred());
        let source = artifact.source().clone();
        let instruction_count = artifact.instruction_count();
        let recovery = artifact.encode_recovery().expect("encode recovery");
        if let Some(package) = CachedPackage::from_compiled(artifact, recovery) {
            self.store(key, &source, instruction_count, package);
        }
    }

    fn collect_command(command: Command, pending: &mut Vec<PendingWrite>) -> BatchEnd {
        match command {
            Command::Store(key, package) => {
                pending.push(PendingWrite::Store(key, package));
                BatchEnd::Continue
            }
            Command::Promote(key, payload) => {
                pending.push(PendingWrite::Promote(key, payload));
                BatchEnd::Continue
            }
            #[cfg(test)]
            Command::Flush(done) => BatchEnd::Flush(done),
            Command::Stop => BatchEnd::Stop,
        }
    }

    fn encode_batch(pending: &mut Vec<PendingWrite>) -> Vec<(u128, Vec<u8>)> {
        let mut encoded = Vec::with_capacity(pending.len());
        for item in pending.drain(..) {
            match item {
                PendingWrite::Store(key, package) => match encode_envelope(&package) {
                    Ok(payload) if payload.len() <= MAX_PACKAGE => encoded.push((key, payload)),
                    Ok(_) => {}
                    Err(error) => log::debug!("persistent cache encode skipped: {error}"),
                },
                PendingWrite::Promote(key, payload) if payload.len() <= MAX_PACKAGE => {
                    encoded.push((key, payload));
                }
                PendingWrite::Promote(_, _) => {}
            }
        }
        encoded
    }

    fn run(
        directory: &Path,
        budget: Budget,
        store: &Mutex<Option<Store>>,
        receiver: &mpsc::Receiver<Command>,
    ) {
        let mut lock = match Store::open(directory.to_path_buf())
            .and_then(|opened| Ok((opened, Store::open_lock(directory)?)))
        {
            Ok((opened, lock)) => {
                *store.lock().expect("cache store poisoned") = Some(opened);
                Some(lock)
            }
            Err(error) => {
                log::warn!(
                    "persistent cache {} unavailable: {error}",
                    directory.display()
                );
                None
            }
        };
        let mut pending = Vec::with_capacity(WRITE_BATCH_MAX);
        while let Ok(first) = receiver.recv() {
            pending.clear();
            let mut end = Self::collect_command(first, &mut pending);
            while matches!(end, BatchEnd::Continue) && pending.len() < WRITE_BATCH_MAX {
                match receiver.try_recv() {
                    Ok(command) => end = Self::collect_command(command, &mut pending),
                    Err(_) => break,
                }
            }
            if !pending.is_empty()
                && let Some(file) = lock.as_mut()
            {
                let encoded = Self::encode_batch(&mut pending);
                if !encoded.is_empty()
                    && let Err(error) = Self::append_batch(directory, file, store, &encoded, budget)
                {
                    log::debug!("persistent cache batch store skipped: {error}");
                }
            }
            match end {
                BatchEnd::Continue => {}
                #[cfg(test)]
                BatchEnd::Flush(done) => {
                    let _ = done.send(());
                }
                BatchEnd::Stop => break,
            }
        }
    }

    /// 持锁后核对 `(st_dev, st_ino)` 是否仍指向当前目录里的 `lock` 文件：平台清空
    /// `code_cache` 后旧 FD 指向已 unlink 的 inode，必须重建目录并重开 `lock` 再加锁。
    fn lock_directory(directory: &Path, lock: &mut File) -> io::Result<()> {
        for _ in 0..LOCK_REOPEN_LIMIT {
            flock(&*lock, FlockOperation::LockExclusive)?;
            let held = lock.metadata()?;
            if held.nlink() > 0
                && let Ok(current) = fs::metadata(directory.join("lock"))
                && current.dev() == held.dev()
                && current.ino() == held.ino()
            {
                return Ok(());
            }
            let _ = flock(&*lock, FlockOperation::Unlock);
            fs::create_dir_all(directory)?;
            *lock = Store::open_lock(directory)?;
        }
        Err(io::Error::other(
            "persistent cache lock replaced repeatedly",
        ))
    }

    /// 先取目录锁再取进程内锁：等待其他进程的写者时，执行线程仍能查询。
    fn append_batch(
        directory: &Path,
        lock: &mut File,
        store: &Mutex<Option<Store>>,
        batch: &[(u128, Vec<u8>)],
        budget: Budget,
    ) -> io::Result<()> {
        Self::lock_directory(directory, lock)?;
        let result = store
            .lock()
            .expect("cache store poisoned")
            .as_mut()
            .map_or(Ok(()), |opened| opened.append_batch(batch, budget));
        let _ = flock(&*lock, FlockOperation::Unlock);
        result
    }

    #[cfg(test)]
    pub(super) fn flush(&self) {
        let Some(active) = &self.active else {
            return;
        };
        let (sender, receiver) = mpsc::sync_channel(0);
        if active.sender.send(Command::Flush(sender)).is_ok() {
            let _ = receiver.recv();
        }
    }

    /// 两代里的包数。
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        let Some(active) = &self.active else {
            return 0;
        };
        let mut guard = active.store.lock().expect("cache store poisoned");
        guard.as_mut().map_or(0, |store| {
            store.refresh().expect("cache refresh");
            store.len()
        })
    }
}

impl Drop for ActiveCache {
    fn drop(&mut self) {
        let _ = self.sender.send(Command::Stop);
        if let Some(join) = self.join.lock().expect("cache worker").take() {
            let _ = join.join();
        }
    }
}
