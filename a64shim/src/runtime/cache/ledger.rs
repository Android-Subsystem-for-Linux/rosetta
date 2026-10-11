//! 缓存目录账本:sentry 推送的全量与增量,执行线程只查本进程内存。
#![forbid(unsafe_code)]

use super::*;

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "com.github.rosetta.Cache.Error")]
pub enum LedgerError {
    NotReady,
    OutOfSync,
    #[zbus(error)]
    ZBus(zbus::Error),
}
#[derive(Default)]
pub(super) struct Directory {
    pub(super) revision: u64,
    pub(super) ready: bool,
    pub(super) available: bool,
    pub(super) entries: BTreeMap<String, BTreeMap<String, u64>>,
}
/// 一个执行进程的缓存目录,由 ExecutorControl 与缓存后台线程共享。
pub struct Ledger {
    pub(super) directory: Mutex<Directory>,
    pub(super) wake: Mutex<Option<mpsc::SyncSender<Command>>>,
    pub(super) dirty: AtomicBool,
    pub(super) resync: AtomicBool,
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
    pub(super) fn notify(&self) {
        self.dirty.store(true, Ordering::Release);
        if let Some(sender) = &*self.wake.lock().expect("cache directory wake") {
            let _ = sender.try_send(Command::Updated);
        }
    }
    pub(super) fn install(
        &self,
        revision: u64,
        available: bool,
        entries: Vec<(String, String, u64)>,
    ) {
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
    pub(super) fn queries(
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
