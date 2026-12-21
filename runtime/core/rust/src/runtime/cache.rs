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
mod worker;

use self::{
    codec::decode_envelope,
    store::{Budget, MappedStore},
    worker::Command,
};
use crate::{
    backend::{CachedPackage, MaterializedPackage},
    source::{Isa, Source},
    target::Target,
};
use std::{
    io,
    path::PathBuf,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread::JoinHandle,
};

const PENDING_COMMANDS: usize = 256;
/// 连续冷未命中达到该阈值时 `stat` 核对 `meta` inode，识别 `code_cache` 清空重建。
const INODE_CHECK_MISS_THRESHOLD: u32 = 64;
pub(super) const MIN_INSTRUCTIONS: usize = 3;
/// 预扫描快速键取入口连续字节数（受入口页剩余字节裁剪）。
pub(super) const FAST_PREFIX_BYTES: usize = 16;

struct ActiveCache {
    target: Target,
    directory: PathBuf,
    budget: Budget,
    /// 读者共享只读视图（无锁探测），仅代际轮换或首次初始化时短暂取写锁重映射。
    reader: Arc<RwLock<Option<MappedStore>>>,
    consecutive_misses: AtomicU32,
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
            .spawn(move || worker::run(&worker_dir, budget, &shared, &receiver))?;
        Ok(Self {
            active: Some(ActiveCache {
                target,
                directory,
                budget,
                reader,
                consecutive_misses: AtomicU32::new(0),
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

    /// 从反汇编后的真实 `Source` 字节派生入口前缀快速键（落盘与精确查表的唯一口径；
    /// 当入口段长度覆盖 `FAST_PREFIX_BYTES.min(page_rem)` 时与预扫描快速键严格一致）。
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

    /// 在持有短读锁前同步代际（仅当 `current_gen` 变化或尚未打开时取写锁重映射）。
    fn with_reader<R>(
        active: &ActiveCache,
        f: impl FnOnce(&MappedStore) -> Option<R>,
    ) -> Option<R> {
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

    #[inline]
    fn note_hit(active: &ActiveCache) {
        if active.consecutive_misses.load(Ordering::Relaxed) != 0 {
            active.consecutive_misses.store(0, Ordering::Relaxed);
        }
    }

    /// 连续冷未命中达阈值时执行一次轻量 `stat` 核对 `meta` inode，修复清空 `code_cache`
    /// 后只读进程滞留于已 unlink inode 的问题；返回是否已重新映射到有效存储。
    fn note_miss(active: &ActiveCache) -> bool {
        if active.consecutive_misses.fetch_add(1, Ordering::Relaxed) + 1
            < INODE_CHECK_MISS_THRESHOLD
        {
            return false;
        }
        if active.consecutive_misses.swap(0, Ordering::Relaxed) >= INODE_CHECK_MISS_THRESHOLD {
            return Self::check_meta_inode(active);
        }
        false
    }

    fn check_meta_inode(active: &ActiveCache) -> bool {
        let current_stat = MappedStore::meta_stat(&active.directory);
        let needs_reopen = {
            let Ok(guard) = active.reader.read() else {
                return false;
            };
            match (guard.as_ref(), current_stat) {
                (Some(store), Some(id)) => store.meta_id() != id,
                (Some(_), None) | (None, Some(_)) => true,
                (None, None) => false,
            }
        };
        if !needs_reopen {
            return false;
        }
        let Ok(mut guard) = active.reader.try_write() else {
            return false;
        };
        let Some(id) = current_stat else {
            *guard = None;
            return false;
        };
        if guard.as_ref().map(MappedStore::meta_id) == Some(id) {
            return true;
        }
        if let Ok(opened) = MappedStore::open_readonly(&active.directory, active.budget) {
            let reopened = opened.is_some();
            *guard = opened;
            return reopened;
        }
        false
    }

    /// `Block::scan` 前置快速查询：先在短 `reader` 读锁内探测并拷贝匹配 `fast_key` 的
    /// 候选压缩载荷，释放 `reader` 锁后再解码并调用 `read_segments` 校验 128 位精确键，
    /// 避免 `reader` 与 `AddressSpace` 形成嵌套锁序；满前缀未命中时惰性求值短块前缀键
    /// `fallback_fast_key` 并再探测一次，使 `< 16 B` 短块同样命中预扫描快路径。
    pub(super) fn candidate_fast(
        &self,
        isa: Isa,
        entry: u64,
        fast_key: u64,
        fallback_fast_key: impl FnOnce() -> Option<u64>,
        mut read_segments: impl FnMut(&[(i64, u32)]) -> Option<Source>,
    ) -> Option<MaterializedPackage> {
        let active = self.active.as_ref()?;
        if let Some(hit) = Self::probe_fast_once(active, isa, entry, fast_key, &mut read_segments) {
            Self::note_hit(active);
            return Some(hit);
        }
        let fallback = fallback_fast_key().filter(|&key| key != fast_key);
        if let Some(key) = fallback
            && let Some(hit) = Self::probe_fast_once(active, isa, entry, key, &mut read_segments)
        {
            Self::note_hit(active);
            return Some(hit);
        }
        if Self::note_miss(active) {
            if let Some(hit) =
                Self::probe_fast_once(active, isa, entry, fast_key, &mut read_segments)
            {
                Self::note_hit(active);
                return Some(hit);
            }
            if let Some(key) = fallback
                && let Some(hit) =
                    Self::probe_fast_once(active, isa, entry, key, &mut read_segments)
            {
                Self::note_hit(active);
                return Some(hit);
            }
        }
        None
    }

    fn probe_fast_once(
        active: &ActiveCache,
        isa: Isa,
        entry: u64,
        fast_key: u64,
        read_segments: &mut impl FnMut(&[(i64, u32)]) -> Option<Source>,
    ) -> Option<MaterializedPackage> {
        let candidates = Self::with_reader(active, |store| {
            let mut found: Vec<(u128, Vec<u8>, bool)> = Vec::new();
            store.for_each_fast(fast_key, |exact_key, payload, old| {
                if !found.iter().any(|(key, _, _)| *key == exact_key) {
                    found.push((exact_key, payload.to_vec(), old));
                }
            });
            (!found.is_empty()).then_some(found)
        })?;
        for (exact_key, payload, old) in candidates {
            let Ok(package) = decode_envelope(&payload) else {
                continue;
            };
            if package.isa() != isa || !package.deferred_deltas().is_empty() {
                continue;
            }
            let Some(source) = read_segments(package.source_segments()) else {
                continue;
            };
            if Self::key(entry, &source, &[]) != exact_key {
                continue;
            }
            let Ok(materialized) = package.materialize(entry, source, Vec::new(), active.target)
            else {
                continue;
            };
            if old {
                active
                    .sender
                    .try_send(Command::Promote(exact_key, fast_key, payload))
                    .ok();
            }
            log::debug!("persistent cache fast hit: isa={isa:?} entry={entry:#x}");
            return Some(materialized);
        }
        None
    }

    /// 完整 `Source` 精确查询：用于回退路径（含 `deferred` 块与短块）与单测。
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
        if let Some(hit) = Self::find_candidate(active, key, fast_key, entry, source, deferred) {
            Self::note_hit(active);
            return Some(hit);
        }
        if Self::note_miss(active)
            && let Some(hit) = Self::find_candidate(active, key, fast_key, entry, source, deferred)
        {
            Self::note_hit(active);
            return Some(hit);
        }
        None
    }

    fn find_candidate(
        active: &ActiveCache,
        key: u128,
        fast_key: u64,
        entry: u64,
        source: &Source,
        deferred: &[u64],
    ) -> Option<MaterializedPackage> {
        let (package, promote) = Self::with_reader(active, |store| {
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
        self.active
            .as_ref()
            .and_then(|active| Self::with_reader(active, |store| Some(store.len())))
            .unwrap_or(0)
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
