//! 同一 App 的 executor 进程共享的持久翻译缓存：每组编译条件一个目录，按代追加。
//!
//! 一代由两个文件组成：`<代>.data` 依次追加完整包，`<代>.index` 为每个包追加一项
//! 定长索引。读者只读索引建立进程内键表，命中时按偏移读取并校验单个包；写者在
//! 目录锁内追加。当前代超出一半预算时开新一代并删除更早的一代，旧一代里仍被命中的
//! 包复制到当前代。这是 Bitcask 的追加数据文件、hint 文件与内存键表，淘汰用两代
//! 分段代替逐项 LRU，文件只追加、不原地修改。
#![forbid(unsafe_code)]

#[cfg(test)]
pub(in crate::runtime) mod tests;

use crate::{backend::Artifact, source::Source, target::Target};
use rustix::fs::{FlockOperation, flock};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::{FileExt, MetadataExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread::JoinHandle,
};

const PENDING_COMMANDS: usize = 64;
const MIN_INSTRUCTIONS: usize = 8;
const MAX_PACKAGE: usize = 1 << 20;
/// 包头：魔数、负载长度、键。负载是 [`Artifact::encode`] 的带校验和信封。
const HEADER_BYTES: usize = 24;
const RECORD_MAGIC: u32 = u32::from_le_bytes(*b"SHC1");
/// 索引项：键、包偏移、负载长度、保留。
const ENTRY_BYTES: usize = 32;

/// 两代合计的上限；每代各占一半。包数只限制进程内键表（每项约 40 字节），
/// 容量由字节数决定：node 一次启动约发布 14 万个包，平均约 1.7 KiB。
#[derive(Clone, Copy, Debug)]
pub(super) struct Budget {
    pub bytes: u64,
    pub packages: usize,
}

impl Budget {
    pub(super) const DEFAULT: Self = Self {
        bytes: 512 << 20,
        packages: 1 << 18,
    };
}

enum Command {
    Store(Box<Artifact>),
    /// 旧一代的命中复制到当前代，相当于 LRU 的 touch。
    Promote(u128, Vec<u8>),
    #[cfg(test)]
    Flush(mpsc::SyncSender<()>),
    Stop,
}

#[derive(Clone, Copy)]
struct Location {
    offset: u64,
    len: u32,
}

struct Generation {
    number: u64,
    data: File,
    index: File,
    keys: HashMap<u128, Location>,
    /// 已读入键表的索引字节数，总是 ENTRY_BYTES 的倍数。
    scanned: u64,
}

impl Generation {
    fn path(directory: &Path, number: u64, suffix: &str) -> PathBuf {
        directory.join(format!("{number:016}.{suffix}"))
    }

    fn open(directory: &Path, number: u64) -> io::Result<Self> {
        let open = |suffix| {
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(Self::path(directory, number, suffix))
        };
        // 索引先于数据创建：只有数据没有索引的一代是删到一半的残留，见 Store::open。
        let index = open("index")?;
        let data = open("data")?;
        let mut generation = Self {
            number,
            data,
            index,
            keys: HashMap::new(),
            scanned: 0,
        };
        generation.refresh()?;
        Ok(generation)
    }

    fn remove(directory: &Path, number: u64) -> io::Result<()> {
        for suffix in ["index", "data"] {
            match fs::remove_file(Self::path(directory, number, suffix)) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        Ok(())
    }

    /// 读入其他进程追加的索引项；不完整的尾项是写到一半的追加，留给下一个写者截断。
    fn refresh(&mut self) -> io::Result<()> {
        let size = self.index.metadata()?.len();
        let end = size - size % ENTRY_BYTES as u64;
        if end <= self.scanned {
            return Ok(());
        }
        let mut bytes = vec![0; (end - self.scanned) as usize];
        self.index.read_exact_at(&mut bytes, self.scanned)?;
        for entry in bytes.as_chunks::<ENTRY_BYTES>().0 {
            let key = u128::from_le_bytes(entry[0..16].try_into().expect("key field"));
            let offset = u64::from_le_bytes(entry[16..24].try_into().expect("offset field"));
            let len = u32::from_le_bytes(entry[24..28].try_into().expect("length field"));
            self.keys.insert(key, Location { offset, len });
        }
        self.scanned = end;
        Ok(())
    }

    fn unlinked(&self) -> io::Result<bool> {
        Ok(self.index.metadata()?.nlink() == 0)
    }

    /// 读取并核对包头；任何不一致都按未命中处理。
    fn read(&self, key: u128, location: Location) -> Option<Vec<u8>> {
        let len = location.len as usize;
        if len > MAX_PACKAGE {
            return None;
        }
        let mut bytes = vec![0; HEADER_BYTES + len];
        self.data.read_exact_at(&mut bytes, location.offset).ok()?;
        let (header, payload) = bytes.split_at(HEADER_BYTES);
        let magic = u32::from_le_bytes(header[0..4].try_into().expect("magic field"));
        let stored_len = u32::from_le_bytes(header[4..8].try_into().expect("length field"));
        let stored_key = u128::from_le_bytes(header[8..24].try_into().expect("key field"));
        (magic == RECORD_MAGIC && stored_len == location.len && stored_key == key)
            .then(|| payload.to_vec())
    }

    /// 调用方持目录锁且刚 refresh 过，`scanned` 就是索引的完整长度。
    fn append(&mut self, key: u128, payload: &[u8]) -> io::Result<()> {
        let len =
            u32::try_from(payload.len()).map_err(|_| io::Error::other("package too large"))?;
        let offset = self.data.metadata()?.len().next_multiple_of(8);
        let mut record = Vec::with_capacity(HEADER_BYTES + payload.len());
        record.extend_from_slice(&RECORD_MAGIC.to_le_bytes());
        record.extend_from_slice(&len.to_le_bytes());
        record.extend_from_slice(&key.to_le_bytes());
        record.extend_from_slice(payload);
        self.data.write_all_at(&record, offset)?;
        // 写者在追加索引项前崩溃留下的半项。
        if self.index.metadata()?.len() != self.scanned {
            self.index.set_len(self.scanned)?;
        }
        let mut entry = [0; ENTRY_BYTES];
        entry[0..16].copy_from_slice(&key.to_le_bytes());
        entry[16..24].copy_from_slice(&offset.to_le_bytes());
        entry[24..28].copy_from_slice(&len.to_le_bytes());
        self.index.write_all_at(&entry, self.scanned)?;
        self.scanned += ENTRY_BYTES as u64;
        self.keys.insert(key, Location { offset, len });
        Ok(())
    }
}

/// 一组编译条件的当前代与上一代。
struct Store {
    directory: PathBuf,
    current: Generation,
    previous: Option<Generation>,
}

impl Store {
    fn open(directory: PathBuf) -> io::Result<Self> {
        fs::create_dir_all(&directory)?;
        let mut numbers = Vec::new();
        let mut data = Vec::new();
        for entry in fs::read_dir(&directory)? {
            let name = entry?.file_name();
            let Some((number, suffix)) = name.to_str().and_then(|name| name.split_once('.')) else {
                continue;
            };
            match (number.parse::<u64>(), suffix) {
                (Ok(number), "index") => numbers.push(number),
                (Ok(number), "data") => data.push(number),
                _ => {}
            }
        }
        numbers.sort_unstable();
        // 只有最新的两代有效；更早的是轮换时没删完的残留，打开着它们的读者不受删除影响。
        // 并发轮换中的新一代号码更大，不会被当成残留。
        let live = numbers.split_off(numbers.len().saturating_sub(2));
        let oldest = live.first().copied().unwrap_or(1);
        for number in numbers
            .into_iter()
            .chain(data)
            .filter(|&number| number < oldest)
        {
            Generation::remove(&directory, number)?;
        }
        let current = Generation::open(&directory, live.last().copied().unwrap_or(1))?;
        let previous = match live.len() {
            2 => Some(Generation::open(&directory, live[0])?),
            _ => None,
        };
        Ok(Self {
            directory,
            current,
            previous,
        })
    }

    fn open_lock(directory: &std::path::Path) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join("lock"))
    }

    fn refresh(&mut self) -> io::Result<()> {
        // 轮换总会先创建下一代；平台清掉缓存目录时当前代已无名字。
        let rotated = self.current.unlinked()?
            || Generation::path(&self.directory, self.current.number + 1, "index").exists();
        if rotated {
            *self = Self::open(self.directory.clone())?;
            return Ok(());
        }
        self.current.refresh()?;
        if let Some(previous) = &mut self.previous {
            previous.refresh()?;
        }
        Ok(())
    }

    /// 返回负载与它是否在上一代。
    fn find(&mut self, key: u128) -> Option<(Vec<u8>, bool)> {
        for (generation, old) in std::iter::once((&mut self.current, false))
            .chain(self.previous.as_mut().map(|it| (it, true)))
        {
            if let Some(&location) = generation.keys.get(&key) {
                let payload = generation.read(key, location);
                if payload.is_none() {
                    generation.keys.remove(&key);
                }
                return payload.map(|payload| (payload, old));
            }
        }
        None
    }

    /// 调用方持目录锁。
    fn append(&mut self, key: u128, payload: &[u8], budget: Budget) -> io::Result<()> {
        self.refresh()?;
        if self.current.keys.contains_key(&key) {
            return Ok(());
        }
        let bytes = self.current.data.metadata()?.len() + (HEADER_BYTES + payload.len()) as u64;
        if bytes > budget.bytes / 2 || self.current.keys.len() >= budget.packages / 2 {
            let next = Generation::open(&self.directory, self.current.number + 1)?;
            if let Some(old) = self.previous.take() {
                Generation::remove(&self.directory, old.number)?;
            }
            self.previous = Some(std::mem::replace(&mut self.current, next));
        }
        self.current.append(key, payload)
    }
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

    fn key(entry: u64, source: &Source, deferred: &[u64]) -> u128 {
        let identity = Artifact::identity(entry, source, deferred).expect("cache identity");
        let bytes = postcard::to_stdvec(&identity).expect("cache key serialization");
        xxhash_rust::xxh3::xxh3_128(&bytes)
    }

    /// 编译路径上的查询：只尝试取锁，缓存线程正在写或尚未打开目录时按未命中处理。
    /// 读取在页缓存命中时只是一次 pread，总比重新编译便宜。
    pub(super) fn candidate(
        &self,
        entry: u64,
        source: &Source,
        deferred: &[u64],
    ) -> Option<Artifact> {
        let active = self.active.as_ref()?;
        if source.execution_entry().is_some() {
            return None;
        }
        let key = Self::key(entry, source, deferred);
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
        let artifact = Artifact::decode(&payload, active.target).ok()?;
        if old {
            active.sender.try_send(Command::Promote(key, payload)).ok();
        }
        let artifact = if artifact.entry() == entry
            && artifact.source() == source
            && artifact.deferred() == deferred
        {
            artifact
        } else {
            artifact.rebase_to(entry, source.clone(), deferred.to_vec())?
        };
        log::debug!(
            "persistent cache hit: isa={:?} entry={entry:#x}",
            source.isa()
        );
        Some(artifact)
    }

    /// 只有不少于 MIN_INSTRUCTIONS 条指令的产物写入缓存，更短的也不必查询。
    pub(super) fn holds(instruction_count: usize) -> bool {
        instruction_count >= MIN_INSTRUCTIONS
    }

    pub(super) fn store(&self, artifact: Artifact) {
        let Some(active) = &self.active else {
            return;
        };
        if artifact.source().execution_entry().is_some()
            || !Self::holds(artifact.instruction_count())
        {
            return;
        }
        // 键与编码都在缓存线程计算，发布者通常持着 Code 锁。
        active
            .sender
            .try_send(Command::Store(Box::new(artifact)))
            .ok();
    }

    fn run(
        directory: &std::path::Path,
        budget: Budget,
        store: &Mutex<Option<Store>>,
        receiver: &mpsc::Receiver<Command>,
    ) {
        let lock = match Store::open(directory.to_path_buf())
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
        while let Ok(command) = receiver.recv() {
            let (key, payload) = match command {
                Command::Store(artifact) => {
                    if lock.is_none() {
                        continue;
                    }
                    match artifact.encode() {
                        Ok(payload) => (
                            Self::key(artifact.entry(), artifact.source(), artifact.deferred()),
                            payload,
                        ),
                        Err(error) => {
                            log::debug!("persistent cache encode skipped: {error}");
                            continue;
                        }
                    }
                }
                Command::Promote(key, payload) => (key, payload),
                #[cfg(test)]
                Command::Flush(done) => {
                    let _ = done.send(());
                    continue;
                }
                Command::Stop => break,
            };
            let Some(lock) = lock.as_ref() else {
                continue;
            };
            if payload.len() > MAX_PACKAGE {
                continue;
            }
            if let Err(error) = Self::append(lock, store, key, &payload, budget) {
                log::debug!("persistent cache store skipped: key={key:032x} {error}");
            }
        }
    }

    /// 先取目录锁再取进程内锁：等待其他进程的写者时，执行线程仍能查询。
    fn append(
        lock: &File,
        store: &Mutex<Option<Store>>,
        key: u128,
        payload: &[u8],
        budget: Budget,
    ) -> io::Result<()> {
        flock(lock, FlockOperation::LockExclusive)?;
        let result = store
            .lock()
            .expect("cache store poisoned")
            .as_mut()
            .map_or(Ok(()), |opened| opened.append(key, payload, budget));
        flock(lock, FlockOperation::Unlock)?;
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
            store.current.keys.len() + store.previous.as_ref().map_or(0, |it| it.keys.len())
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
