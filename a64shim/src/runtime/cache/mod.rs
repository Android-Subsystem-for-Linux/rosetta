//! 不可变的多块缓存包与执行进程的后台缓存线程。执行线程从不等待
//! 文件 I/O、解码或预备索引的写者;拿不到即按 miss 本地编译。
#![forbid(unsafe_code)]

use super::sys;

mod bundle;
mod prepared;
#[cfg(test)]
mod tests;

use crate::{
    abi::GuestPc,
    translate::{CodeTier, ContractId, Emission, EntryContract},
};
use bundle::{Bundle, Record};
use prepared::{Prepared, State};
#[cfg(feature = "probe")]
use std::sync::atomic::AtomicU64;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

const MAX_BYTES: usize = 1 << 20;
const MAX_RECORDS: usize = 64;
const PREPARED_BYTES: usize = 32 << 20;
const PREPARED_RECORDS: usize = 4096;
const MIN_SOURCE_WORDS: usize = 16;

enum Command {
    RequestGroup(String),
    Store(String, Arc<Emission>, usize),
    Stop,
}

pub struct CacheRuntime {
    prefix: String,
    state: Arc<Mutex<State>>,
    sender: mpsc::SyncSender<Command>,
    stop: Arc<AtomicBool>,
    join: Mutex<Option<JoinHandle<()>>>,
    queued: Arc<AtomicUsize>,
    #[cfg(feature = "probe")]
    imports: AtomicU64,
}
impl CacheRuntime {
    pub fn start(
        data_dir: std::path::PathBuf,
        capacity: u64,
        hwcap1: u64,
        hwcap2: u64,
    ) -> std::io::Result<Self> {
        if !data_dir.is_absolute() || data_dir.as_os_str().as_encoded_bytes().contains(&0) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "cache dataDir must be an absolute path without NUL",
            ));
        }
        let state = Arc::new(Mutex::new(State {
            records: BTreeMap::new(),
            requested: HashMap::new(),
            loaded: HashMap::new(),
            loaded_count: 0,
            bytes: 0,
            count: 0,
            clock: 0,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = mpsc::sync_channel(PREPARED_RECORDS);
        let queued = Arc::new(AtomicUsize::new(0));
        let pending = Arc::clone(&queued);
        let shared = Arc::clone(&state);
        let stopping = Arc::clone(&stop);
        let join = std::thread::Builder::new()
            .name("a64-cache".into())
            .spawn(move || {
                Self::run(
                    sys::CacheStorage::new(data_dir, MAX_BYTES),
                    shared,
                    stopping,
                    pending,
                    receiver,
                );
            })?;
        Ok(Self {
            prefix: format!(
                "{}:{capacity:x}:{hwcap1:x}:{hwcap2:x}",
                env!("A64_COMPILER_FINGERPRINT")
            ),
            state,
            sender,
            stop,
            join: Mutex::new(Some(join)),
            queued,
            #[cfg(feature = "probe")]
            imports: AtomicU64::new(0),
        })
    }
    pub fn admitted(words: usize) -> bool {
        words >= MIN_SOURCE_WORDS
    }
    pub fn group(&self, fingerprint: u128, words: usize) -> String {
        format!("{}:{fingerprint:032x}:{words:x}", self.prefix)
    }
    /// 根源码指纹用于快速筛选,重定位后仍须由运行时核对全部源码依赖。
    /// 依赖失效只跳过该条记录,继续寻找同一入口的其他候选。
    pub fn candidate(
        &self,
        group: &str,
        pc: GuestPc,
        entry: EntryContract,
        checked: bool,
        words: &[u32],
        mut matches: impl FnMut(&Emission) -> bool,
    ) -> Option<Emission> {
        let mut state = self.state.try_lock().ok()?;
        state.clock = state.clock.wrapping_add(1);
        let clock = state.clock;
        for tier in [CodeTier::Region, CodeTier::Plain] {
            for policy in [checked, !checked] {
                if tier == CodeTier::Plain && policy != checked {
                    break;
                }
                let Some(entries) = state.records.get_mut(&(
                    group.to_owned(),
                    (pc.0 & 4095) as u16,
                    entry.id.0,
                    policy,
                )) else {
                    continue;
                };
                for item in entries
                    .iter_mut()
                    .filter(|item| item.record.emission.tier == tier)
                {
                    let emission = &item.record.emission;
                    let count = emission.source_words.len();
                    if count > words.len() {
                        continue;
                    }
                    if words[..count] != emission.source_words {
                        continue;
                    }
                    let mut emission = emission.clone();
                    emission.rebase(pc);
                    if !matches(&emission) {
                        continue;
                    }
                    item.touched = clock;
                    return Some(emission);
                }
            }
        }
        None
    }
    pub fn prefetch(&self, group: &str) {
        if self.stop.load(Ordering::Relaxed) {
            return;
        }
        let Ok(mut state) = self.state.try_lock() else {
            return;
        };
        let now = Instant::now();
        if state
            .requested
            .get(group)
            .is_some_and(|when| now.duration_since(*when) < Duration::from_secs(1))
        {
            return;
        }
        if state.requested.len() >= PREPARED_RECORDS {
            state
                .requested
                .retain(|_, when| now.duration_since(*when) < Duration::from_secs(1));
            if state.requested.len() >= PREPARED_RECORDS {
                return;
            }
        }
        if self
            .sender
            .try_send(Command::RequestGroup(group.to_owned()))
            .is_ok()
        {
            state.requested.insert(group.to_owned(), now);
        }
    }
    pub fn candidates(
        &self,
        group: &str,
        pc: GuestPc,
        mut needed: impl FnMut(GuestPc, ContractId) -> bool,
    ) -> Vec<Emission> {
        let Ok(state) = self.state.try_lock() else {
            return Vec::new();
        };
        let mut result = Vec::new();
        let mut bytes = 0;
        let start = (group.to_owned(), 0, 0, false);
        let end = (group.to_owned(), u16::MAX, u32::MAX, true);
        for tier in [CodeTier::Region, CodeTier::Plain] {
            for ((_, offset, _, _), entries) in state.records.range(start.clone()..=end.clone()) {
                for item in entries
                    .iter()
                    .filter(|item| item.record.emission.tier == tier)
                {
                    let target = GuestPc((pc.0 & !4095) + u64::from(*offset));
                    if !needed(target, item.record.emission.entry.id) {
                        continue;
                    }
                    if result.len() == MAX_RECORDS || bytes + item.bytes > MAX_BYTES {
                        return result;
                    }
                    let mut emission = item.record.emission.clone();
                    emission.rebase(target);
                    bytes += item.bytes;
                    result.push(emission);
                }
            }
        }
        result
    }
    pub fn store(&self, group: &str, emission: &Arc<Emission>) {
        if emission.tier == CodeTier::Profiling
            || !Self::admitted(emission.source_word_count())
            || self.stop.load(Ordering::Relaxed)
        {
            return;
        }
        let bytes = Prepared::emission_size(emission);
        if bytes > PREPARED_BYTES {
            return;
        }
        if self
            .queued
            .fetch_update(Ordering::AcqRel, Ordering::Relaxed, |current| {
                (current + bytes <= PREPARED_BYTES).then_some(current + bytes)
            })
            .is_err()
        {
            return;
        }
        if self
            .sender
            .try_send(Command::Store(
                group.to_owned(),
                Arc::clone(emission),
                bytes,
            ))
            .is_err()
        {
            self.queued.fetch_sub(bytes, Ordering::AcqRel);
        }
    }
    pub fn imported(&self) {
        #[cfg(feature = "probe")]
        self.imports.fetch_add(1, Ordering::Relaxed);
    }
    #[cfg(feature = "probe")]
    pub fn imports(&self) -> u64 {
        self.imports.load(Ordering::Relaxed)
    }

    #[cfg(feature = "probe")]
    pub fn probe_store(
        data_dir: std::path::PathBuf,
        group: &str,
        tag: u16,
        pause: Option<&str>,
    ) -> std::io::Result<()> {
        use crate::{arena::table::Geometry, translate::block};
        let mut words = vec![0xd503201f; 32];
        words.extend([0xd2800000 | (u32::from(tag) << 5), 0xd4000001]);
        let emission = block::compile(
            GuestPc(0),
            &words,
            EntryContract::canonical(None),
            Geometry::for_capacity(1 << 40).expect("probe geometry"),
        )
        .map_err(|error| std::io::Error::other(format!("probe translation: {error:?}")))?;
        let bytes = Bundle {
            records: vec![Record {
                offset: 0,
                emission,
            }],
        }
        .encode()
        .map_err(std::io::Error::other)?;
        sys::CacheStorage::new(data_dir, MAX_BYTES).probe_publication(group, &bytes, pause)
    }

    #[cfg(any(test, feature = "probe"))]
    pub fn probe_persisted(data_dir: &std::path::Path, group: &str) -> usize {
        let mut storage = sys::CacheStorage::new(data_dir.to_owned(), MAX_BYTES);
        let mut count = 0;
        storage.load_group(
            group,
            &AtomicBool::new(false),
            |_| false,
            |_, bytes| {
                if Bundle::decode(bytes).is_ok() {
                    count += 1;
                    true
                } else {
                    false
                }
            },
        );
        count
    }

    /// 仅供 release 诊断调用,测量与产品相同的编解码和候选路径。
    #[cfg(feature = "probe")]
    pub fn probe_costs(words: &[u32], rounds: usize) -> (u64, u64, u64, usize, usize) {
        use crate::{arena::table::Geometry, translate::block};
        let pc = GuestPc(0x10000);
        let entry = EntryContract::canonical(None);
        let geometry = Geometry::for_capacity(1 << 40).unwrap();
        let emission = block::compile(pc, words, entry, geometry).unwrap();
        let faults = emission.fault_recipes.len();
        let mut portable = emission.clone();
        portable.rebase(GuestPc(0));
        let bundle = Bundle {
            records: vec![Record {
                offset: 0,
                emission: portable,
            }],
        };
        let bytes = bundle.encode().unwrap();
        let state = Arc::new(Mutex::new(State {
            records: BTreeMap::new(),
            requested: HashMap::new(),
            loaded: HashMap::new(),
            loaded_count: 0,
            bytes: 0,
            count: 0,
            clock: 0,
        }));
        state
            .lock()
            .unwrap()
            .insert("cost", bundle.records[0].clone());
        let (sender, _receiver) = mpsc::sync_channel(1);
        let cache = Self {
            prefix: String::new(),
            state,
            sender,
            stop: Arc::new(AtomicBool::new(false)),
            join: Mutex::new(None),
            queued: Arc::new(AtomicUsize::new(0)),
            imports: AtomicU64::new(0),
        };
        let start = Instant::now();
        for _ in 0..rounds {
            std::hint::black_box(
                block::compile(pc, std::hint::black_box(words), entry, geometry).unwrap(),
            );
        }
        let compile = start.elapsed().as_nanos() / rounds as u128;
        let start = Instant::now();
        for _ in 0..rounds {
            std::hint::black_box(xxhash_rust::xxh3::xxh3_128(&bytes));
            std::hint::black_box(Bundle::decode(std::hint::black_box(&bytes)).unwrap());
        }
        let decode = start.elapsed().as_nanos() / rounds as u128;
        let start = Instant::now();
        for _ in 0..rounds {
            std::hint::black_box(
                cache
                    .candidate(
                        "cost",
                        pc,
                        entry,
                        false,
                        std::hint::black_box(words),
                        |_| true,
                    )
                    .unwrap(),
            );
        }
        let candidate = start.elapsed().as_nanos() / rounds as u128;
        (
            compile as u64,
            decode as u64,
            candidate as u64,
            bytes.len(),
            faults,
        )
    }

    fn load(
        storage: &mut sys::CacheStorage,
        state: &Mutex<State>,
        stop: &AtomicBool,
        groups: HashSet<String>,
    ) {
        for group in groups {
            if stop.load(Ordering::Acquire) {
                return;
            }
            storage.load_group(
                &group,
                stop,
                |key| state.lock().expect("prepared cache").is_loaded(&group, key),
                |key, bytes| {
                    let Ok(bundle) = Bundle::decode(bytes) else {
                        return false;
                    };
                    let mut state = state.lock().expect("prepared cache");
                    for record in bundle.records {
                        state.insert(&group, record);
                    }
                    state.mark_loaded(group.clone(), key);
                    true
                },
            );
        }
    }
    fn store_records(
        storage: &mut sys::CacheStorage,
        state: &Mutex<State>,
        stop: &AtomicBool,
        records: BTreeMap<String, Vec<Record>>,
    ) {
        for (group, records) in records {
            let mut chunks = vec![records];
            while let Some(records) = chunks.pop() {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                let bundle = Bundle { records };
                let Ok(bytes) = bundle.encode() else {
                    continue;
                };
                if bytes.len() > MAX_BYTES || bundle.records.len() > MAX_RECORDS {
                    if bundle.records.len() > 1 {
                        let mut left = bundle.records;
                        let right = left.split_off(left.len() / 2);
                        chunks.push(right);
                        chunks.push(left);
                    }
                    continue;
                }
                match storage.store_batch(&group, &bytes) {
                    Ok(key) => state
                        .lock()
                        .expect("prepared cache")
                        .mark_loaded(group.clone(), key),
                    Err(error) => log::debug!("cache publication skipped: {error}"),
                }
            }
        }
    }
    fn run(
        mut storage: sys::CacheStorage,
        state: Arc<Mutex<State>>,
        stop: Arc<AtomicBool>,
        queued: Arc<AtomicUsize>,
        receiver: mpsc::Receiver<Command>,
    ) {
        let mut pending = None;
        while !stop.load(Ordering::Acquire) {
            let first = if let Some(command) = pending.take() {
                Ok(command)
            } else {
                receiver.recv()
            };
            let first = match first {
                Ok(Command::Stop) | Err(_) => return,
                Ok(command) => command,
            };
            let mut bytes = match &first {
                Command::Store(_, _, bytes) => *bytes,
                _ => 0,
            };
            let urgent = matches!(&first, Command::RequestGroup(_));
            let mut commands = vec![first];
            let deadline = Instant::now() + Duration::from_millis(4);
            while commands.len() < MAX_RECORDS {
                let next = if urgent {
                    receiver.try_recv().ok()
                } else {
                    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                        break;
                    };
                    receiver.recv_timeout(remaining).ok()
                };
                match next {
                    Some(Command::Stop) => return,
                    Some(command) => {
                        let size = match &command {
                            Command::Store(_, _, bytes) => *bytes,
                            _ => 0,
                        };
                        if bytes + size > MAX_BYTES {
                            pending = Some(command);
                            break;
                        }
                        bytes += size;
                        commands.push(command);
                    }
                    None => break,
                }
            }
            let mut groups = HashSet::new();
            let mut records: BTreeMap<String, Vec<Record>> = BTreeMap::new();
            for command in commands {
                match command {
                    Command::Stop => return,
                    Command::RequestGroup(group) => {
                        groups.insert(group);
                    }
                    Command::Store(group, emission, bytes) => {
                        let mut portable = (*emission).clone();
                        portable.rebase(GuestPc(0));
                        let record = Record {
                            offset: (emission.guest_pc.0 & 4095) as u16,
                            emission: portable,
                        };
                        state
                            .lock()
                            .expect("prepared cache")
                            .insert(&group, record.clone());
                        records.entry(group).or_default().push(record);
                        queued.fetch_sub(bytes, Ordering::AcqRel);
                    }
                }
            }
            Self::load(&mut storage, &state, &stop, groups);
            Self::store_records(&mut storage, &state, &stop, records);
            storage.finish_batch();
            if !stop.load(Ordering::Acquire) {
                storage.maintain(|bytes| Bundle::decode(bytes).is_ok());
            }
        }
    }
    pub fn stop(&self) {
        let mut join = self.join.lock().expect("cache thread");
        self.stop.store(true, Ordering::Release);
        let _ = self.sender.try_send(Command::Stop);
        if let Some(thread) = join.take() {
            let _ = thread.join();
        }
    }
}
impl Drop for CacheRuntime {
    fn drop(&mut self) {
        self.stop();
    }
}
