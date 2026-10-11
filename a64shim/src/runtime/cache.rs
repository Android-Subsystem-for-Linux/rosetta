//! 不可变的多块缓存包与执行进程的后台缓存线程。执行线程从不等待 RPC、
//! 磁盘、解码或预备索引的写者;拿不到即按 miss 本地编译。
#![forbid(unsafe_code)]

use super::sys;
use crate::{
    abi::GuestPc,
    translate::{Emission, EntryContract},
};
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
const CALL_TIMEOUT: Duration = Duration::from_millis(100);
const PATH: &str = "/com/github/rosetta/Sentry/Cache";
const INTERFACE: &str = "com.github.rosetta.Cache";

#[derive(serde::Serialize, serde::Deserialize, Clone)]
struct Record {
    offset: u16,
    emission: Emission,
}
#[derive(serde::Serialize, serde::Deserialize)]
struct Bundle {
    records: Vec<Record>,
}
impl Bundle {
    fn encode(&self) -> Result<Vec<u8>, postcard::Error> {
        postcard::to_stdvec(self)
    }
    fn decode(bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.len() > MAX_BYTES {
            return Err("oversized bundle");
        }
        let bundle: Self = postcard::from_bytes(bytes).map_err(|_| "invalid bundle")?;
        if bundle.records.len() > MAX_RECORDS {
            return Err("too many bundle records");
        }
        for record in &bundle.records {
            if record.offset >= 4096 || record.offset & 3 != 0 || record.emission.guest_pc.0 != 0 {
                return Err("invalid portable entry");
            }
            record.emission.validate()?;
        }
        Ok(bundle)
    }
}
struct Prepared {
    record: Record,
    bytes: usize,
    touched: u64,
}
impl Prepared {
    fn size(record: &Record) -> usize {
        Self::emission_size(&record.emission)
    }
    fn emission_size(e: &Emission) -> usize {
        std::mem::size_of::<Self>()
            + e.code.len() * 4
            + e.source_words.len() * 4
            + e.relocations.len() * std::mem::size_of::<crate::translate::Relocation>()
            + e.exits.len() * std::mem::size_of::<crate::translate::Exit>()
            + e.fault_recipes
                .iter()
                .map(|recipe| {
                    std::mem::size_of::<crate::translate::FaultRecipe>()
                        + recipe.vector_spills.len() * std::mem::size_of::<(u8, u32)>()
                })
                .sum::<usize>()
    }
}
struct State {
    records: BTreeMap<(String, u16, u32, bool), Vec<Prepared>>,
    requested: HashMap<String, Instant>,
    loaded: HashSet<(String, String)>,
    bytes: usize,
    count: usize,
    clock: u64,
}
impl State {
    fn mark_loaded(&mut self, group: String, key: String) {
        if self.loaded.len() >= PREPARED_RECORDS
            && let Some(oldest) = self.loaded.iter().next().cloned()
        {
            self.loaded.remove(&oldest);
        }
        self.loaded.insert((group, key));
    }
    fn insert(&mut self, group: &str, record: Record) {
        let bytes = Prepared::size(&record);
        if bytes > PREPARED_BYTES {
            return;
        }
        let key = (
            group.to_owned(),
            record.offset,
            record.emission.entry.id.0,
            record.emission.source_check_resume.is_some(),
        );
        if self.records.get(&key).is_some_and(|entries| {
            entries.iter().any(|entry| {
                entry.record.emission.source_hash == record.emission.source_hash
                    && entry.record.emission.source_bytes == record.emission.source_bytes
            })
        }) {
            return;
        }
        while self.count >= PREPARED_RECORDS || self.bytes + bytes > PREPARED_BYTES {
            let oldest = self
                .records
                .iter()
                .flat_map(|(key, entries)| {
                    entries
                        .iter()
                        .enumerate()
                        .map(move |(index, entry)| (key.clone(), index, entry.touched))
                })
                .min_by_key(|(_, _, touched)| *touched);
            let Some((key, index, _)) = oldest else {
                break;
            };
            let entries = self.records.get_mut(&key).unwrap();
            let removed = entries.swap_remove(index);
            self.bytes -= removed.bytes;
            self.count -= 1;
            if entries.is_empty() {
                self.records.remove(&key);
            }
            self.loaded.retain(|(group, _)| group != &key.0);
        }
        self.clock = self.clock.wrapping_add(1);
        self.records.entry(key).or_default().push(Prepared {
            record,
            bytes,
            touched: self.clock,
        });
        self.bytes += bytes;
        self.count += 1;
    }
}
enum Command {
    RequestGroup(String),
    Store(String, Arc<Emission>, usize),
    Updated,
    Stop,
}

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "com.github.rosetta.Cache.Error")]
pub enum LedgerError {
    NotReady,
    OutOfSync,
    #[zbus(error)]
    ZBus(zbus::Error),
}
#[derive(Default)]
struct Directory {
    revision: u64,
    ready: bool,
    available: bool,
    entries: BTreeMap<String, BTreeMap<String, u64>>,
}
/// 一个执行进程的缓存目录,由 ExecutorControl 与缓存后台线程共享。
pub struct Ledger {
    directory: Mutex<Directory>,
    wake: Mutex<Option<mpsc::SyncSender<Command>>>,
    dirty: AtomicBool,
    resync: AtomicBool,
}
impl Default for Ledger {
    fn default() -> Self {
        Self {
            directory: Mutex::new(Directory::default()),
            wake: Mutex::new(None),
            dirty: AtomicBool::new(false),
            resync: AtomicBool::new(true),
        }
    }
}
impl Ledger {
    #[cfg(feature = "probe")]
    pub fn probe_contains(&self, group: &str, key: &str) -> (u64, bool, bool) {
        let directory = self.directory.lock().expect("cache directory");
        (
            directory.revision,
            directory.available,
            directory
                .entries
                .get(group)
                .is_some_and(|entries| entries.contains_key(key)),
        )
    }
    pub fn updated(
        &self,
        base_revision: u64,
        revision: u64,
        available: bool,
        upsert: Vec<(String, String, u64)>,
        removed: Vec<(String, String)>,
    ) -> Result<u64, LedgerError> {
        let mut directory = self.directory.lock().expect("cache directory");
        if !directory.ready {
            return Err(LedgerError::NotReady);
        }
        if revision <= directory.revision {
            return Ok(directory.revision);
        }
        if base_revision != directory.revision {
            directory.ready = false;
            drop(directory);
            self.resync.store(true, Ordering::Release);
            self.notify();
            return Err(LedgerError::OutOfSync);
        }
        for (group, key, length) in upsert {
            directory
                .entries
                .entry(group)
                .or_default()
                .insert(key, length);
        }
        for (group, key) in removed {
            if let Some(entries) = directory.entries.get_mut(&group) {
                entries.remove(&key);
                if entries.is_empty() {
                    directory.entries.remove(&group);
                }
            }
        }
        directory.available = available;
        directory.revision = revision;
        drop(directory);
        self.notify();
        Ok(revision)
    }
    fn notify(&self) {
        self.dirty.store(true, Ordering::Release);
        if let Some(sender) = &*self.wake.lock().expect("cache directory wake") {
            let _ = sender.try_send(Command::Updated);
        }
    }
    fn install(&self, revision: u64, available: bool, entries: Vec<(String, String, u64)>) {
        let mut groups: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
        for (group, key, length) in entries {
            groups.entry(group).or_default().insert(key, length);
        }
        let mut directory = self.directory.lock().expect("cache directory");
        *directory = Directory {
            revision,
            ready: true,
            available,
            entries: groups,
        };
        self.resync.store(false, Ordering::Release);
        self.dirty.store(true, Ordering::Release);
    }
    fn queries(
        &self,
        groups: &[String],
        loaded: &HashSet<(String, String)>,
    ) -> Vec<(String, String, u64)> {
        let directory = self.directory.lock().expect("cache directory");
        if !directory.ready || !directory.available {
            return Vec::new();
        }
        groups
            .iter()
            .flat_map(|group| {
                directory
                    .entries
                    .get(group)
                    .into_iter()
                    .flat_map(move |entries| {
                        entries
                            .iter()
                            .filter(move |(key, length)| {
                                !loaded.contains(&(group.clone(), (*key).clone()))
                                    && **length <= MAX_BYTES as u64
                            })
                            .map(move |(key, length)| (group.clone(), key.clone(), *length))
                    })
            })
            .collect()
    }
}

pub struct CacheRuntime {
    ledger: Arc<Ledger>,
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
        control: Arc<sys::ControlRuntime>,
        capacity: u64,
        hwcap1: u64,
        hwcap2: u64,
    ) -> std::io::Result<Self> {
        Self::spawn(control.ledger(), capacity, hwcap1, hwcap2, move |stop| {
            loop {
                if stop.load(Ordering::Acquire) {
                    return None;
                }
                match control.connection() {
                    Some(Ok(connection)) => return Some(connection),
                    Some(Err(_)) => return None,
                    None => std::thread::sleep(Duration::from_millis(4)),
                }
            }
        })
    }
    #[cfg(feature = "probe")]
    pub fn connected(
        connection: zbus::Connection,
        capacity: u64,
        hwcap1: u64,
        hwcap2: u64,
    ) -> std::io::Result<Self> {
        Self::spawn(
            sys::ControlServer::ledger_on(&connection)?,
            capacity,
            hwcap1,
            hwcap2,
            move |_| Some(connection),
        )
    }
    fn spawn(
        ledger: Arc<Ledger>,
        capacity: u64,
        hwcap1: u64,
        hwcap2: u64,
        connect: impl FnOnce(&AtomicBool) -> Option<zbus::Connection> + Send + 'static,
    ) -> std::io::Result<Self> {
        let state = Arc::new(Mutex::new(State {
            records: BTreeMap::new(),
            requested: HashMap::new(),
            loaded: HashSet::new(),
            bytes: 0,
            count: 0,
            clock: 0,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = mpsc::sync_channel(PREPARED_RECORDS);
        *ledger.wake.lock().expect("cache directory wake") = Some(sender.clone());
        let directory = Arc::clone(&ledger);
        ledger.resync.store(true, Ordering::Release);
        let queued = Arc::new(AtomicUsize::new(0));
        let pending = Arc::clone(&queued);
        let shared = Arc::clone(&state);
        let stopping = Arc::clone(&stop);
        let join = std::thread::Builder::new()
            .name("a64-cache".into())
            .spawn(move || {
                if let Some(connection) = connect(&stopping) {
                    futures_lite::future::block_on(Self::run(
                        connection, directory, shared, stopping, pending, receiver,
                    ));
                }
            })?;
        Ok(Self {
            ledger,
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
    pub fn candidate(
        &self,
        group: &str,
        pc: GuestPc,
        entry: EntryContract,
        checked: bool,
        words: &[u32],
    ) -> Option<Emission> {
        let mut state = self.state.try_lock().ok()?;
        state.clock = state.clock.wrapping_add(1);
        let clock = state.clock;
        let entries = state.records.get_mut(&(
            group.to_owned(),
            (pc.0 & 4095) as u16,
            entry.id.0,
            checked,
        ))?;
        for item in entries {
            let emission = &item.record.emission;
            let count = emission.source_words.len();
            if count > words.len() {
                continue;
            }
            let bytes: Vec<u8> = words[..count]
                .iter()
                .flat_map(|word| word.to_le_bytes())
                .collect();
            if xxhash_rust::xxh3::xxh3_64(&bytes) != emission.source_hash {
                continue;
            }
            item.touched = clock;
            let mut emission = emission.clone();
            emission.rebase(pc);
            return Some(emission);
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
    pub fn candidates(&self, group: &str, pc: GuestPc) -> Vec<Emission> {
        let Ok(state) = self.state.try_lock() else {
            return Vec::new();
        };
        let mut result = Vec::new();
        let mut bytes = 0;
        let start = (group.to_owned(), 0, 0, false);
        let end = (group.to_owned(), u16::MAX, u32::MAX, true);
        for ((_, offset, _, _), entries) in state.records.range(start..=end) {
            for item in entries {
                if result.len() == MAX_RECORDS || bytes + item.bytes > MAX_BYTES {
                    return result;
                }
                let mut emission = item.record.emission.clone();
                emission.rebase(GuestPc((pc.0 & !4095) + u64::from(*offset)));
                bytes += item.bytes;
                result.push(emission);
            }
        }
        result
    }
    pub fn store(&self, group: &str, emission: &Arc<Emission>) {
        if !Self::admitted(emission.source_words.len()) || self.stop.load(Ordering::Relaxed) {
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
            loaded: HashSet::new(),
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
            ledger: Arc::new(Ledger::default()),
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
                    .candidate("cost", pc, entry, false, std::hint::black_box(words))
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

    async fn call<B: serde::Serialize + zbus::zvariant::DynamicType>(
        connection: &zbus::Connection,
        stop: &AtomicBool,
        name: &str,
        body: &B,
    ) -> zbus::Result<zbus::Message> {
        Self::call_with_timeout(connection, stop, name, body, CALL_TIMEOUT).await
    }
    async fn call_with_timeout<B: serde::Serialize + zbus::zvariant::DynamicType>(
        connection: &zbus::Connection,
        stop: &AtomicBool,
        name: &str,
        body: &B,
        timeout: Duration,
    ) -> zbus::Result<zbus::Message> {
        if stop.load(Ordering::Acquire) {
            return Err(zbus::Error::Failure("cache request cancelled".into()));
        }
        futures_lite::future::race(
            connection.call_method(None::<&str>, PATH, Some(INTERFACE), name, body),
            async {
                let start = Instant::now();
                loop {
                    async_io::Timer::after(Duration::from_millis(4)).await;
                    if stop.load(Ordering::Acquire) {
                        return Err(zbus::Error::Failure("cache request cancelled".into()));
                    }
                    if start.elapsed() >= timeout {
                        return Err(zbus::Error::Failure(
                            "cache request deadline exceeded".into(),
                        ));
                    }
                }
            },
        )
        .await
    }
    async fn synchronize(connection: &zbus::Connection, ledger: &Ledger, stop: &AtomicBool) {
        ledger.directory.lock().expect("cache directory").ready = false;
        let Ok(reply) =
            Self::call_with_timeout(connection, stop, "Ledger", &(), Duration::from_secs(5)).await
        else {
            return;
        };
        type Reply = (u64, bool, Vec<(String, String, u64)>);
        if let Ok((revision, available, entries)) = reply.body().deserialize::<Reply>() {
            ledger.install(revision, available, entries);
        }
    }
    async fn load(
        connection: &zbus::Connection,
        ledger: &Ledger,
        state: &Mutex<State>,
        stop: &AtomicBool,
        groups: Vec<String>,
    ) {
        let queries = ledger.queries(&groups, &state.lock().expect("prepared cache").loaded);
        let mut batch = Vec::new();
        let mut bytes = 0;
        for (group, key, length) in queries {
            if batch.len() == MAX_RECORDS || bytes + length > MAX_BYTES as u64 {
                Self::load_batch(connection, state, stop, &batch).await;
                batch.clear();
                bytes = 0;
            }
            bytes += length;
            batch.push((group, key));
        }
        Self::load_batch(connection, state, stop, &batch).await;
    }
    async fn load_batch(
        connection: &zbus::Connection,
        state: &Mutex<State>,
        stop: &AtomicBool,
        queries: &[(String, String)],
    ) {
        if queries.is_empty() {
            return;
        }
        let Ok(reply) = Self::call(connection, stop, "Load", &(queries,)).await else {
            return;
        };
        type Reply = (
            Vec<(u8, u32)>,
            Vec<(u32, String, String, u32, u64, u64)>,
            Vec<zbus::zvariant::OwnedFd>,
        );
        let Ok((results, entries, fds)) = reply.body().deserialize::<Reply>() else {
            return;
        };
        let files: Vec<std::os::fd::OwnedFd> = fds.into_iter().map(Into::into).collect();
        if results.len() != queries.len()
            || entries.len() > MAX_RECORDS
            || files.len() > MAX_RECORDS
        {
            return;
        }
        let mut remove = Vec::new();
        let mut total = 0;
        for (query, group, key, index, offset, length) in entries {
            if stop.load(Ordering::Acquire) {
                return;
            }
            if queries.get(query as usize) != Some(&(group.clone(), key.clone()))
                || results.get(query as usize) != Some(&(0, 1))
                || length > MAX_BYTES as u64
                || total + length > MAX_BYTES as u64
            {
                continue;
            }
            let Some(file) = files.get(index as usize) else {
                continue;
            };
            total += length;
            let mut bytes = vec![0u8; length as usize];
            let valid = sys::file_bytes(file, offset, &mut bytes)
                .is_ok_and(|count| count == bytes.len())
                && format!("{:032x}", xxhash_rust::xxh3::xxh3_128(&bytes)) == key;
            match if valid {
                Bundle::decode(&bytes)
            } else {
                Err("invalid cache content")
            } {
                Ok(bundle) => {
                    let mut state = state.lock().expect("prepared cache");
                    for record in bundle.records {
                        state.insert(&group, record);
                    }
                    state.mark_loaded(group, key);
                }
                Err(_) => remove.push((group, key)),
            }
        }
        if !remove.is_empty() {
            let _ = Self::call(connection, stop, "Remove", &(remove,)).await;
        }
    }
    async fn store_batch(
        connection: &zbus::Connection,
        state: &Mutex<State>,
        stop: &AtomicBool,
        entries: &[(String, String, u64, u64)],
        bytes: &[u8],
    ) {
        if entries.is_empty() {
            return;
        }
        let Ok(file) = sys::cache_payload(bytes) else {
            return;
        };
        if let Ok(reply) = Self::call(
            connection,
            stop,
            "Store",
            &(entries, zbus::zvariant::Fd::from(&file)),
        )
        .await
            && let Ok(statuses) = reply.body().deserialize::<Vec<u8>>()
        {
            let mut state = state.lock().expect("prepared cache");
            for ((group, key, _, _), status) in entries.iter().zip(statuses) {
                if status == 0 || status == 1 {
                    state.mark_loaded(group.clone(), key.clone());
                }
            }
        }
    }
    async fn store_records(
        connection: &zbus::Connection,
        state: &Mutex<State>,
        stop: &AtomicBool,
        records: BTreeMap<String, Vec<Record>>,
    ) {
        let mut entries = Vec::new();
        let mut payload = Vec::new();
        for (group, records) in records {
            let mut chunks = vec![records];
            while let Some(records) = chunks.pop() {
                let bundle = Bundle { records };
                let Ok(bytes) = bundle.encode() else {
                    continue;
                };
                if bytes.len() > MAX_BYTES {
                    if bundle.records.len() > 1 {
                        let mut left = bundle.records;
                        let right = left.split_off(left.len() / 2);
                        chunks.push(right);
                        chunks.push(left);
                    }
                    continue;
                }
                if payload.len() + bytes.len() > MAX_BYTES || entries.len() == MAX_RECORDS {
                    Self::store_batch(connection, state, stop, &entries, &payload).await;
                    entries.clear();
                    payload.clear();
                }
                let key = format!("{:032x}", xxhash_rust::xxh3::xxh3_128(&bytes));
                entries.push((group.clone(), key, payload.len() as u64, bytes.len() as u64));
                payload.extend_from_slice(&bytes);
            }
        }
        Self::store_batch(connection, state, stop, &entries, &payload).await;
    }
    async fn run(
        connection: zbus::Connection,
        ledger: Arc<Ledger>,
        state: Arc<Mutex<State>>,
        stop: Arc<AtomicBool>,
        queued: Arc<AtomicUsize>,
        receiver: mpsc::Receiver<Command>,
    ) {
        let mut pending = None;
        while !stop.load(Ordering::Acquire) {
            if ledger.resync.load(Ordering::Acquire) {
                Self::synchronize(&connection, &ledger, &stop).await;
            }
            let refresh = ledger.dirty.swap(false, Ordering::AcqRel);
            let first = if refresh {
                Ok(Command::Updated)
            } else if let Some(command) = pending.take() {
                Ok(command)
            } else if ledger.resync.load(Ordering::Acquire) {
                match receiver.recv_timeout(Duration::from_millis(100)) {
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    Ok(command) => Ok(command),
                }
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
            let urgent = matches!(&first, Command::RequestGroup(_) | Command::Updated);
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
                    Command::Updated => {
                        groups.extend(
                            state
                                .lock()
                                .expect("prepared cache")
                                .requested
                                .keys()
                                .cloned(),
                        );
                    }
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
            Self::load(
                &connection,
                &ledger,
                &state,
                &stop,
                groups.into_iter().collect(),
            )
            .await;
            Self::store_records(&connection, &state, &stop, records).await;
        }
    }
    pub fn stop(&self) {
        *self.ledger.wake.lock().expect("cache directory wake") = None;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{arena::table::Geometry, translate::block};
    struct Fixture;
    impl Fixture {
        async fn peers() -> (zbus::Connection, zbus::Connection) {
            let (server, client) = std::os::unix::net::UnixStream::pair().unwrap();
            let (server, client) = futures_lite::future::zip(
                zbus::connection::Builder::async_io_unix_stream(server)
                    .p2p()
                    .server(zbus::Guid::generate())
                    .unwrap()
                    .build(),
                zbus::connection::Builder::async_io_unix_stream(client)
                    .p2p()
                    .build(),
            )
            .await;
            (server.unwrap(), client.unwrap())
        }
        /// 本进程中指向 `file` 同一 inode 的描述符数。并行运行的其他测试也在
        /// 开关 FD,只数 payload 的副本才能判断迟到回复是否留下了引用。
        fn copies(file: &std::os::fd::OwnedFd) -> usize {
            use std::os::unix::fs::MetadataExt;
            let target = rustix::fs::fstat(file).unwrap();
            std::fs::read_dir("/proc/self/fd")
                .unwrap()
                .filter_map(|entry| entry.ok())
                .filter_map(|entry| std::fs::metadata(entry.path()).ok())
                .filter(|meta| meta.dev() == target.st_dev && meta.ino() == target.st_ino)
                .count()
        }
        fn fd_paths() -> Vec<(String, std::path::PathBuf)> {
            let mut paths: Vec<_> = std::fs::read_dir("/proc/self/fd")
                .unwrap()
                .filter_map(|entry| entry.ok())
                .filter_map(|entry| {
                    std::fs::read_link(entry.path())
                        .ok()
                        .map(|path| (entry.file_name().to_string_lossy().into_owned(), path))
                })
                .collect();
            paths.sort();
            paths
        }
        async fn same_copies(file: &std::os::fd::OwnedFd, expected: usize) {
            let start = Instant::now();
            loop {
                let actual = Self::copies(file);
                if actual == expected {
                    return;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(1),
                    "late cache reply retained an FD: expected {expected}, got {actual}, {:?}",
                    Self::fd_paths()
                );
                async_io::Timer::after(Duration::from_millis(4)).await;
            }
        }
        async fn reply(
            connection: &zbus::Connection,
            request: &zbus::Message,
            file: Option<&std::os::fd::OwnedFd>,
        ) {
            let entries = if file.is_some() {
                vec![(0u32, "group", "late", 0u32, 0u64, 4u64)]
            } else {
                Vec::new()
            };
            let results = if file.is_some() {
                vec![(0u8, 1u32)]
            } else {
                vec![(1u8, 0u32)]
            };
            connection
                .reply(
                    &request.header(),
                    &(
                        results,
                        entries,
                        file.into_iter()
                            .map(zbus::zvariant::Fd::from)
                            .collect::<Vec<_>>(),
                    ),
                )
                .await
                .unwrap();
        }
        async fn healthy(
            client: &zbus::Connection,
            server: &zbus::Connection,
            requests: &mut zbus::MessageStream,
        ) {
            use futures_lite::StreamExt;
            let stop = AtomicBool::new(false);
            let queries = (vec![("group", "late")],);
            let (reply, ()) = futures_lite::future::zip(
                CacheRuntime::call(client, &stop, "Load", &queries),
                async {
                    let request = requests.next().await.unwrap().unwrap();
                    Self::reply(server, &request, None).await;
                },
            )
            .await;
            drop(reply.unwrap());
        }
        fn record(pc: u64, checked: bool) -> Record {
            let mut words = vec![0xd503201f; 32];
            words.extend([0xd2800020, 0xd4000001]);
            let compile = if checked {
                block::compile_checked
            } else {
                block::compile
            };
            let mut emission = compile(
                GuestPc(pc),
                &words,
                EntryContract::canonical(None),
                Geometry::for_capacity(1 << 40).unwrap(),
            )
            .unwrap();
            emission.rebase(GuestPc(0));
            Record {
                offset: (pc & 4095) as u16,
                emission,
            }
        }
        fn state() -> State {
            State {
                records: BTreeMap::new(),
                requested: HashMap::new(),
                loaded: HashSet::new(),
                bytes: 0,
                count: 0,
                clock: 0,
            }
        }
    }
    #[test]
    fn immutable_bundle_retains_complete_rebaseable_emissions() {
        let original = Fixture::record(0x10100, true);
        let bundle = Bundle {
            records: vec![original.clone(), Fixture::record(0x10200, false)],
        };
        let bytes = bundle.encode().unwrap();
        let mut decoded = Bundle::decode(&bytes).unwrap();
        assert_eq!(decoded.records.len(), 2);
        assert_eq!(decoded.records[0].emission.code, original.emission.code);
        assert_eq!(
            decoded.records[0].emission.fault_recipes,
            original.emission.fault_recipes
        );
        assert_eq!(
            decoded.records[0].emission.relocations,
            original.emission.relocations
        );
        assert_eq!(
            decoded.records[0].emission.source_words,
            original.emission.source_words
        );
        decoded.records[0].emission.rebase(GuestPc(0x20100));
        decoded.records[0].emission.validate().unwrap();
        assert_eq!(
            decoded.records[0].emission.exits[0].target,
            crate::translate::ExitTarget::Syscall(GuestPc(0x20188))
        );
    }
    #[test]
    fn compact_register_locations_reconstruct_all_registers() {
        use crate::{isa::Reg, translate::ValueLocation};
        let mut record = Fixture::record(0x10000, false);
        let recipe = record.emission.fault_recipes.first_mut().unwrap();
        recipe.registers[0] = ValueLocation::Constant(0xfedcba9876543210);
        recipe.registers[1] = ValueLocation::VectorLane {
            vector: 31,
            lane: 1,
        };
        recipe.registers[2] = ValueLocation::Image(24);
        recipe.registers[3] = ValueLocation::NativeStack(-32);
        recipe.registers[4] = ValueLocation::Biased {
            reg: Reg::X17,
            delta: -8192,
        };
        recipe.registers[5] = ValueLocation::Mapped(Reg::X16);
        recipe.registers[30] = ValueLocation::Hardware(Reg::X17);
        let bytes = postcard::to_stdvec(recipe).unwrap();
        let decoded: crate::translate::FaultRecipe = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(decoded, *recipe);
    }
    #[test]
    fn prepared_records_are_bounded_and_distinguish_entry_policy() {
        let mut state = Fixture::state();
        for i in 0..PREPARED_RECORDS + 8 {
            state.insert(&format!("group-{i}"), Fixture::record(0x10000, false));
        }
        assert_eq!(state.count, PREPARED_RECORDS);
        assert!(state.bytes <= PREPARED_BYTES);
        assert!(!state.records.contains_key(&("group-0".into(), 0, 0, false)));
        state.insert("last", Fixture::record(0x10000, false));
        state.insert("last", Fixture::record(0x10000, true));
        assert!(state.records.contains_key(&("last".into(), 0, 0, false)));
        assert!(state.records.contains_key(&("last".into(), 0, 0, true)));
    }
    #[test]
    fn malformed_or_oversized_bundles_do_not_become_prepared_entries() {
        assert!(Bundle::decode(&[]).is_err());
        assert!(Bundle::decode(&vec![0; MAX_BYTES + 1]).is_err());
        let mut record = Fixture::record(0x10000, false);
        record.emission.body_offset = u32::MAX;
        let bytes = Bundle {
            records: vec![record],
        }
        .encode()
        .unwrap();
        assert!(Bundle::decode(&bytes).is_err());
    }

    #[test]
    fn cache_deadline_stop_and_late_reply_release_fds() {
        use futures_lite::StreamExt;
        futures_lite::future::block_on(futures_lite::future::race(
            async {
                let (server, client) = Fixture::peers().await;
                let mut requests = zbus::MessageStream::from(&server);
                let file = sys::cache_payload(b"late").unwrap();
                let stop = AtomicBool::new(false);
                let queries = (vec![("group", "late")],);
                // 先预热连接、定时器反应器和普通的带 FD 回复。
                let (reply, ()) = futures_lite::future::zip(
                    CacheRuntime::call(&client, &stop, "Load", &queries),
                    async {
                        let request = requests.next().await.unwrap().unwrap();
                        Fixture::reply(&server, &request, Some(&file)).await;
                    },
                )
                .await;
                drop(reply.unwrap());
                async_io::Timer::after(Duration::from_millis(4)).await;
                let before = Fixture::copies(&file);
                for _ in 0..64 {
                    let (result, ()) = futures_lite::future::zip(
                        CacheRuntime::call(&client, &stop, "Load", &queries),
                        async {
                            let request = requests.next().await.unwrap().unwrap();
                            async_io::Timer::after(CALL_TIMEOUT + Duration::from_millis(20)).await;
                            Fixture::reply(&server, &request, Some(&file)).await;
                        },
                    )
                    .await;
                    assert!(matches!(result,Err(zbus::Error::Failure(reason))
                    if reason=="cache request deadline exceeded"));
                    // 同一 socket 上不带 FD 的回复排在迟到回复之后,说明接收已经
                    // 完成,此时再统计 recvmsg 的临时 FD 才准确。
                    Fixture::healthy(&client, &server, &mut requests).await;
                    Fixture::same_copies(&file, before).await;
                }
                let connected = client.clone();
                let cache =
                    CacheRuntime::spawn(Arc::new(Ledger::default()), 1 << 40, 0, 0, move |_| {
                        Some(connected)
                    })
                    .unwrap();
                cache.prefetch("stop-in-flight");
                let request = requests.next().await.unwrap().unwrap();
                let start = Instant::now();
                cache.stop();
                assert!(
                    start.elapsed() < CALL_TIMEOUT,
                    "stop waited for the RPC deadline"
                );
                Fixture::reply(&server, &request, Some(&file)).await;
                Fixture::healthy(&client, &server, &mut requests).await;
                Fixture::same_copies(&file, before).await;
                let connected = client.clone();
                let idle =
                    CacheRuntime::spawn(Arc::new(Ledger::default()), 1 << 40, 0, 0, move |_| {
                        Some(connected)
                    })
                    .unwrap();
                async_io::Timer::after(Duration::from_millis(10)).await;
                let start = Instant::now();
                idle.stop();
                assert!(
                    start.elapsed() < CALL_TIMEOUT,
                    "idle cache thread did not wake on stop"
                );
            },
            async {
                async_io::Timer::after(Duration::from_secs(20)).await;
                panic!("cache cancellation probe did not complete");
            },
        ));
    }
    #[test]
    fn ledger_precedes_content_and_queued_local_records_are_already_prepared() {
        use futures_lite::StreamExt;
        futures_lite::future::block_on(async {
            let (server, client) = Fixture::peers().await;
            let mut requests = zbus::MessageStream::from(&server);
            let ready = Arc::new(std::sync::Barrier::new(2));
            let worker = Arc::clone(&ready);
            let cache =
                CacheRuntime::spawn(Arc::new(Ledger::default()), 1 << 40, 0, 0, move |_| {
                    worker.wait();
                    Some(client)
                })
                .unwrap();
            let record = Fixture::record(0x10000, false);
            let words = record.emission.source_words.clone();
            cache.prefetch("order");
            cache.store("order", &Arc::new(record.emission));
            ready.wait();
            let ledger = requests.next().await.unwrap().unwrap();
            assert_eq!(ledger.header().member().unwrap().as_str(), "Ledger");
            server
                .reply(
                    &ledger.header(),
                    &(1u64, true, vec![("order", "existing", 4u64)]),
                )
                .await
                .unwrap();
            let fetch = requests.next().await.unwrap().unwrap();
            assert_eq!(fetch.header().member().unwrap().as_str(), "Load");
            assert!(
                cache
                    .candidate(
                        "order",
                        GuestPc(0x10000),
                        EntryContract::canonical(None),
                        false,
                        &words
                    )
                    .is_some()
            );
            Fixture::reply(&server, &fetch, None).await;
            let publish = requests.next().await.unwrap().unwrap();
            assert_eq!(publish.header().member().unwrap().as_str(), "Store");
            server.reply(&publish.header(), &vec![0u8]).await.unwrap();
            cache.stop();
        });
    }

    #[test]
    fn ledger_installs_full_and_applies_whole_continuous_intervals() {
        let ledger = Ledger::default();
        assert!(matches!(
            ledger.updated(1, 2, true, vec![], vec![]),
            Err(LedgerError::NotReady)
        ));
        ledger.install(10, true, vec![("g".into(), "a".into(), 3)]);
        assert_eq!(
            ledger
                .updated(
                    10,
                    12,
                    true,
                    vec![("g".into(), "b".into(), 4), ("h".into(), "c".into(), 5)],
                    vec![("g".into(), "a".into())]
                )
                .unwrap(),
            12
        );
        let queries = ledger.queries(&["g".into(), "h".into()], &HashSet::new());
        assert_eq!(
            queries,
            vec![("g".into(), "b".into(), 4), ("h".into(), "c".into(), 5)]
        );
        // 迟到的旧重复批次既不能撤销删除,也不能加回过期内容。
        assert_eq!(
            ledger
                .updated(10, 12, false, vec![("g".into(), "stale".into(), 6)], vec![])
                .unwrap(),
            12
        );
        assert_eq!(
            ledger.queries(&["g".into(), "h".into()], &HashSet::new()),
            queries
        );
    }
    #[test]
    fn ledger_gap_schedules_full_without_mutating_old_contents() {
        let ledger = Ledger::default();
        let (sender, receiver) = mpsc::sync_channel(1);
        *ledger.wake.lock().unwrap() = Some(sender);
        ledger.install(10, true, vec![("g".into(), "a".into(), 3)]);
        assert!(matches!(
            ledger.updated(11, 12, true, vec![("g".into(), "b".into(), 4)], vec![]),
            Err(LedgerError::OutOfSync)
        ));
        assert!(ledger.resync.load(Ordering::Acquire));
        assert!(matches!(receiver.try_recv(), Ok(Command::Updated)));
        assert!(ledger.queries(&["g".into()], &HashSet::new()).is_empty());
        assert_eq!(ledger.directory.lock().unwrap().entries["g"]["a"], 3);
        ledger.install(12, true, vec![("g".into(), "b".into(), 4)]);
        assert_eq!(
            ledger.queries(&["g".into()], &HashSet::new()),
            vec![("g".into(), "b".into(), 4)]
        );
        assert!(!ledger.resync.load(Ordering::Acquire));
    }
    #[test]
    fn ledger_wakeup_is_bounded_and_excludes_already_prepared_content() {
        let ledger = Ledger::default();
        let (sender, receiver) = mpsc::sync_channel(1);
        *ledger.wake.lock().unwrap() = Some(sender);
        ledger.install(1, true, vec![]);
        for revision in 2..=100 {
            ledger
                .updated(
                    revision - 1,
                    revision,
                    true,
                    vec![("g".into(), format!("key-{revision}"), 4)],
                    vec![],
                )
                .unwrap();
        }
        assert!(matches!(receiver.try_recv(), Ok(Command::Updated)));
        assert!(receiver.try_recv().is_err());
        let loaded = HashSet::from([("g".into(), "key-2".into())]);
        let queries = ledger.queries(&["g".into()], &loaded);
        assert_eq!(queries.len(), 98);
        assert!(!queries.iter().any(|(_, key, _)| key == "key-2"));
        ledger.updated(100, 101, false, vec![], vec![]).unwrap();
        assert!(ledger.queries(&["g".into()], &HashSet::new()).is_empty());
    }
}
