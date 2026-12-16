//! 同一 App 的 executor 进程共享的持久翻译缓存（`SHC3`）：每组编译条件一个目录，跨进程共享只读 `mmap`。
//!
//! 进程 `Cache::start` 同步 `mmap` 活跃两代的共享哈希表与数据区（< 0.1 ms，无私有 `HashMap`），
//! 热路径查询零 syscall、零互斥锁、零 `pread`/双拷贝；支持在 `Block::scan` 之前按入口 16 B 前缀
//! 直接定位并精确校验完整源码字节，命中跳过前端反汇编直通 L1。
#![deny(unsafe_code)]

mod codec;
#[allow(
    unsafe_code,
    reason = "isolated MAP_SHARED mmap wrapper for SHC3 persistent cache"
)]
mod mmap;
mod store;
#[cfg(test)]
pub(in crate::runtime) mod tests;

use self::{
    codec::{decode_envelope, encode_envelope},
    store::{Budget, MAX_PACKAGE, MappedStore},
};
use crate::{
    backend::{CachedPackage, MaterializedPackage},
    source::{Isa, Source},
    target::Target,
};
use rustix::fs::{FlockOperation, flock};
use std::{
    fs::{self, File},
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock, mpsc},
    thread::JoinHandle,
};

const PENDING_COMMANDS: usize = 256;
const WRITE_BATCH_MAX: usize = 32;
const LOCK_REOPEN_LIMIT: usize = 8;
pub(super) const MIN_INSTRUCTIONS: usize = 3;
/// 预扫描快速键取入口连续字节数（受入口页剩余字节裁剪）。
pub(super) const FAST_PREFIX_BYTES: usize = 16;

enum Command {
    Store(u128, u64, Box<CachedPackage>),
    /// 旧一代命中原样前移到当前代，零解压零重压。
    Promote(u128, u64, Vec<u8>),
    #[cfg(test)]
    Flush(mpsc::SyncSender<()>),
    Stop,
}

enum PendingWrite {
    Store(u128, u64, Box<CachedPackage>),
    Promote(u128, u64, Vec<u8>),
}

enum BatchEnd {
    Continue,
    #[cfg(test)]
    Flush(mpsc::SyncSender<()>),
    Stop,
}

struct ActiveCache {
    target: Target,
    directory: PathBuf,
    budget: Budget,
    /// 读者共享只读视图（无锁探测），仅代际轮换或首次初始化时短暂取写锁重映射。
    reader: Arc<RwLock<Option<MappedStore>>>,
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

    /// `directory` 为 None 时不使用持久缓存。若磁盘已有 `SHC3` 目录，同步只读 `mmap` 立即可命中。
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
        let directory = directory.join(Self::group(target));
        let initial = match MappedStore::open_readonly(&directory, budget) {
            Ok(opened) => opened,
            Err(error) => {
                log::debug!(
                    "persistent cache {} readonly attach deferred: {error}",
                    directory.display()
                );
                None
            }
        };
        let reader = Arc::new(RwLock::new(initial));
        let (sender, receiver) = mpsc::sync_channel(PENDING_COMMANDS);
        let shared = Arc::clone(&reader);
        let worker_dir = directory.clone();
        let join = std::thread::Builder::new()
            .name("shim-cache".into())
            .spawn(move || Self::run(&worker_dir, budget, &shared, &receiver))?;
        Ok(Self {
            active: Some(ActiveCache {
                target,
                directory,
                budget,
                reader,
                sender,
                join: Mutex::new(Some(join)),
            }),
        })
    }

    /// 零分配流式 128 位精确键：覆盖 ISA、页内偏移、各源码段相对 `entry` 的偏移与原始字节，
    /// 以及所有 `deferred` 相对偏移。跨页重定位（4096 字节对齐平移）保持键不变。
    pub(super) fn key(entry: u64, source: &Source, deferred: &[u64]) -> u128 {
        let mut hasher = xxhash_rust::xxh3::Xxh3::new();
        hasher.update(&[match source.isa() {
            Isa::A64 => 0u8,
            Isa::X64 => 1u8,
        }]);
        hasher.update(&((entry & 0xfff) as u16).to_le_bytes());
        hasher.update(&(source.segments().len() as u64).to_le_bytes());
        for segment in source.segments() {
            let delta = i64::try_from(i128::from(segment.start()) - i128::from(entry))
                .expect("segment delta within i64");
            hasher.update(&delta.to_le_bytes());
            hasher.update(&(segment.bytes().len() as u64).to_le_bytes());
            hasher.update(segment.bytes());
        }
        hasher.update(&(deferred.len() as u64).to_le_bytes());
        for &pc in deferred {
            let delta = i64::try_from(i128::from(pc) - i128::from(entry))
                .expect("deferred delta within i64");
            hasher.update(&delta.to_le_bytes());
        }
        hasher.digest128()
    }

    /// 64 位预扫描前缀键（非 0）：由 `(isa, entry & 0xfff, prefix)` 计算。
    pub(super) fn fast_key(isa: Isa, entry: u64, prefix: &[u8]) -> u64 {
        let mut hasher = xxhash_rust::xxh3::Xxh3::new();
        hasher.update(&[match isa {
            Isa::A64 => 0u8,
            Isa::X64 => 1u8,
        }]);
        hasher.update(&((entry & 0xfff) as u16).to_le_bytes());
        hasher.update(&[prefix.len() as u8]);
        hasher.update(prefix);
        let digest = hasher.digest();
        if digest == 0 { 1 } else { digest }
    }

    /// 从已有 `Source` 派生入口前缀快速键（用于单测或回退路径）。
    pub(super) fn fast_key_for_source(entry: u64, source: &Source) -> u64 {
        let page_rem = 4096usize - (entry as usize & 0xfff);
        let want = FAST_PREFIX_BYTES.min(page_rem);
        let prefix = source
            .segments()
            .iter()
            .find(|seg| seg.start() <= entry && entry < seg.end())
            .map_or(&[][..], |seg| {
                let off = (entry - seg.start()) as usize;
                let end = (off + want).min(seg.bytes().len());
                &seg.bytes()[off..end]
            });
        Self::fast_key(source.isa(), entry, prefix)
    }

    /// 在持有短读锁前同步代际（仅当 `epoch` 变化或尚未打开时取写锁重映射）。
    fn with_reader<R>(&self, f: impl FnOnce(&MappedStore) -> Option<R>) -> Option<R> {
        let active = self.active.as_ref()?;
        {
            let guard = active.reader.read().ok()?;
            if let Some(store) = guard.as_ref()
                && !store.needs_remap()
            {
                return f(store);
            }
        }
        if let Ok(mut guard) = active.reader.try_write() {
            match guard.as_mut() {
                Some(store) => {
                    let _ = store.remap();
                }
                None => {
                    if let Ok(Some(opened)) =
                        MappedStore::open_readonly(&active.directory, active.budget)
                    {
                        *guard = Some(opened);
                    }
                }
            }
        }
        let guard = active.reader.read().ok()?;
        let store = guard.as_ref()?;
        f(store)
    }

    /// `Block::scan` 前置快速查询：按入口前缀键在无锁共享表探测候选，解压后调用
    /// `read_segments` 读取实际 guest 代码段并核对 128 位精确键，命中直通 L1。
    pub(super) fn candidate_fast(
        &self,
        isa: Isa,
        entry: u64,
        fast_key: u64,
        mut read_segments: impl FnMut(&[(i64, u32)]) -> Option<Source>,
    ) -> Option<MaterializedPackage> {
        let active = self.active.as_ref()?;
        let hit = self.with_reader(|store| {
            let ((package, source), exact_key, payload, old) =
                store.probe_fast(fast_key, |exact_key, payload| {
                    let package = decode_envelope(payload).ok()?;
                    if package.isa() != isa || !package.deferred_deltas().is_empty() {
                        return None;
                    }
                    let source = read_segments(package.source_segments())?;
                    if Self::key(entry, &source, &[]) != exact_key {
                        return None;
                    }
                    Some((package, source))
                })?;
            let promote = old.then(|| (exact_key, payload.to_vec()));
            Some((package, source, promote))
        })?;
        let (package, source, promote) = hit;
        let materialized = package
            .materialize(entry, source, Vec::new(), active.target)
            .ok()?;
        if let Some((exact_key, payload)) = promote {
            active
                .sender
                .try_send(Command::Promote(exact_key, fast_key, payload))
                .ok();
        }
        log::debug!("persistent cache fast hit: isa={isa:?} entry={entry:#x}");
        Some(materialized)
    }

    /// 完整 `Source` 精确查询：用于回退路径（含 `deferred` 块）与单测。
    pub(super) fn candidate(
        &self,
        key: u128,
        fast_key: u64,
        entry: u64,
        source: &Source,
        deferred: &[u64],
    ) -> Option<MaterializedPackage> {
        let active = self.active.as_ref()?;
        if source.execution_entry().is_some() || !source.reads().is_empty() {
            return None;
        }
        let (package, promote) = self.with_reader(|store| {
            let (payload, old) = store.find_exact(key, fast_key)?;
            let package = decode_envelope(payload).ok()?;
            let promote = old.then(|| payload.to_vec());
            Some((package, promote))
        })?;
        let materialized = package
            .materialize(entry, source.clone(), deferred.to_vec(), active.target)
            .ok()?;
        if let Some(payload) = promote {
            active
                .sender
                .try_send(Command::Promote(key, fast_key, payload))
                .ok();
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
        fast_key: u64,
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
            .try_send(Command::Store(key, fast_key, Box::new(package)))
            .ok();
    }

    #[cfg(test)]
    pub(super) fn store_artifact(&self, artifact: crate::backend::Artifact) {
        let key = Self::key(artifact.entry(), artifact.source(), artifact.deferred());
        let fast_key = Self::fast_key_for_source(artifact.entry(), artifact.source());
        let source = artifact.source().clone();
        let instruction_count = artifact.instruction_count();
        let recovery = artifact.encode_recovery().expect("encode recovery");
        if let Some(package) = CachedPackage::from_compiled(artifact, recovery) {
            self.store(key, fast_key, &source, instruction_count, package);
        }
    }

    fn collect_command(command: Command, pending: &mut Vec<PendingWrite>) -> BatchEnd {
        match command {
            Command::Store(key, fast_key, package) => {
                pending.push(PendingWrite::Store(key, fast_key, package));
                BatchEnd::Continue
            }
            Command::Promote(key, fast_key, payload) => {
                pending.push(PendingWrite::Promote(key, fast_key, payload));
                BatchEnd::Continue
            }
            #[cfg(test)]
            Command::Flush(done) => BatchEnd::Flush(done),
            Command::Stop => BatchEnd::Stop,
        }
    }

    fn encode_batch(pending: &mut Vec<PendingWrite>) -> Vec<(u128, u64, Vec<u8>)> {
        let mut encoded = Vec::with_capacity(pending.len());
        for item in pending.drain(..) {
            match item {
                PendingWrite::Store(key, fast_key, package) => match encode_envelope(&package) {
                    Ok(payload) if payload.len() <= MAX_PACKAGE => {
                        encoded.push((key, fast_key, payload));
                    }
                    Ok(_) => {}
                    Err(error) => log::debug!("persistent cache encode skipped: {error}"),
                },
                PendingWrite::Promote(key, fast_key, payload) if payload.len() <= MAX_PACKAGE => {
                    encoded.push((key, fast_key, payload));
                }
                PendingWrite::Promote(_, _, _) => {}
            }
        }
        encoded
    }

    fn run(
        directory: &Path,
        budget: Budget,
        reader: &RwLock<Option<MappedStore>>,
        receiver: &mpsc::Receiver<Command>,
    ) {
        let mut lock = match MappedStore::open_lock(directory) {
            Ok(lock) => Some(lock),
            Err(error) => {
                log::warn!(
                    "persistent cache {} unavailable: {error}",
                    directory.display()
                );
                None
            }
        };
        let mut writer: Option<MappedStore> = None;
        if let Some(file) = lock.as_mut()
            && Self::lock_directory(directory, file).is_ok()
        {
            match MappedStore::open_writable(directory, budget) {
                Ok(opened) => {
                    writer = Some(opened);
                    if let Ok(Some(ro)) = MappedStore::open_readonly(directory, budget) {
                        *reader.write().expect("cache reader poisoned") = Some(ro);
                    }
                }
                Err(error) => {
                    log::warn!(
                        "persistent cache {} init skipped: {error}",
                        directory.display()
                    );
                }
            }
            let _ = flock(&*file, FlockOperation::Unlock);
        }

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
                    && let Err(error) =
                        Self::append_batch(directory, budget, file, &mut writer, reader, &encoded)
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
            *lock = MappedStore::open_lock(directory)?;
        }
        Err(io::Error::other(
            "persistent cache lock replaced repeatedly",
        ))
    }

    fn append_batch(
        directory: &Path,
        budget: Budget,
        lock: &mut File,
        writer: &mut Option<MappedStore>,
        reader: &RwLock<Option<MappedStore>>,
        batch: &[(u128, u64, Vec<u8>)],
    ) -> io::Result<()> {
        Self::lock_directory(directory, lock)?;
        let result = (|| {
            if writer.is_none() {
                *writer = Some(MappedStore::open_writable(directory, budget)?);
            }
            if let Some(store) = writer.as_mut() {
                store.append_batch(batch)?;
                let writer_meta = store.meta_id();
                if let Ok(mut guard) = reader.write() {
                    match guard.as_mut() {
                        Some(ro) if ro.meta_id() != writer_meta => {
                            if let Ok(Some(fresh)) = MappedStore::open_readonly(directory, budget) {
                                *guard = Some(fresh);
                            }
                        }
                        Some(ro) if ro.needs_remap() => {
                            let _ = ro.remap();
                        }
                        None => {
                            if let Ok(Some(ro)) = MappedStore::open_readonly(directory, budget) {
                                *guard = Some(ro);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Ok(())
        })();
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
        self.with_reader(|store| Some(store.len())).unwrap_or(0)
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
