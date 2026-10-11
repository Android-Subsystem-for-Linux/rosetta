//! 不可变的多块缓存包与执行进程的后台缓存线程。执行线程从不等待 RPC、
//! 磁盘、解码或预备索引的写者;拿不到即按 miss 本地编译。
#![forbid(unsafe_code)]

use super::sys;

mod bundle;
mod ledger;
mod prepared;
#[cfg(test)]
mod tests;

use crate::{
    abi::GuestPc,
    translate::{Emission, EntryContract},
};
use bundle::{Bundle, Record};
pub use ledger::{Ledger, LedgerError};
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
const CALL_TIMEOUT: Duration = Duration::from_millis(100);
const PATH: &str = "/com/github/rosetta/Sentry/Cache";
const INTERFACE: &str = "com.github.rosetta.Cache";

enum Command {
    RequestGroup(String),
    Store(String, Arc<Emission>, usize),
    Updated,
    Stop,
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
        control: Arc<super::control::ControlRuntime>,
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
            super::control::ControlServer::ledger_on(&connection)?,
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
