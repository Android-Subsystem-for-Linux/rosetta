//! 普通文件缓存的原子发布与有界读取。只在 a64-cache 后台使用。
#![forbid(unsafe_code)]

use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime},
};

struct Package {
    path: PathBuf,
    key: String,
    bytes: u64,
    modified: SystemTime,
    live: bool,
}

pub(crate) struct CacheStorage {
    root: PathBuf,
    maximum_package: usize,
    temporary: u64,
    directories: HashSet<PathBuf>,
    last_maintenance: Option<Instant>,
    dirty: bool,
}

impl CacheStorage {
    const DISK_BYTES: u64 = 256 << 20;
    const DISK_PACKAGES: usize = 16384;
    const TEMPORARY_AGE: Duration = Duration::from_secs(60);
    const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(1);

    pub(crate) fn new(data_dir: PathBuf, maximum_package: usize) -> Self {
        Self {
            root: data_dir.join("code_cache/a64shim"),
            maximum_package,
            temporary: 0,
            directories: HashSet::new(),
            last_maintenance: None,
            dirty: false,
        }
    }

    fn group_path(&self, group: &str) -> PathBuf {
        self.root.join(format!(
            "{:032x}",
            xxhash_rust::xxh3::xxh3_128(group.as_bytes())
        ))
    }

    fn package_key(path: &Path) -> Option<&str> {
        let key = path.file_name()?.to_str()?.strip_suffix(".cache")?;
        (key.len() == 32
            && key
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()))
        .then_some(key)
    }

    fn read_package(&self, path: &Path, key: &str) -> io::Result<(File, Vec<u8>)> {
        let mut file = File::open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() > self.maximum_package as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid cache file size",
            ));
        }
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        Read::by_ref(&mut file)
            .take(self.maximum_package as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() != metadata.len() as usize
            || bytes.len() > self.maximum_package
            || format!("{:032x}", xxhash_rust::xxh3::xxh3_128(&bytes)) != key
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid cache content",
            ));
        }
        Ok((file, bytes))
    }

    pub(crate) fn load_group(
        &mut self,
        group: &str,
        stop: &AtomicBool,
        mut loaded: impl FnMut(&str) -> bool,
        mut consume: impl FnMut(String, &[u8]) -> bool,
    ) {
        let Ok(entries) = fs::read_dir(self.group_path(group)) else {
            return;
        };
        for entry in entries.flatten() {
            if stop.load(Ordering::Acquire) {
                return;
            }
            let path = entry.path();
            let Some(key) = Self::package_key(&path) else {
                continue;
            };
            if loaded(key) {
                continue;
            }
            match self.read_package(&path, key) {
                Ok((file, bytes)) if consume(key.to_owned(), &bytes) => {
                    // Coalesce repeated imports; the execution path never touches mtime.
                    if file
                        .metadata()
                        .and_then(|meta| meta.modified())
                        .is_ok_and(|modified| {
                            modified
                                .elapsed()
                                .is_ok_and(|age| age >= Duration::from_secs(1))
                        })
                    {
                        let _ = file.set_modified(SystemTime::now());
                    }
                }
                Ok(_) => {
                    let _ = fs::remove_file(&path);
                }
                Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                    let _ = fs::remove_file(&path);
                }
                Err(_) => {}
            }
        }
    }

    pub(crate) fn store_batch(&mut self, group: &str, bytes: &[u8]) -> io::Result<String> {
        self.publish(group, bytes, |_| {})
    }

    fn publish(
        &mut self,
        group: &str,
        bytes: &[u8],
        mut observe: impl FnMut(&str),
    ) -> io::Result<String> {
        if bytes.len() > self.maximum_package {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "oversized cache package",
            ));
        }
        self.dirty = true;
        let directory = self.group_path(group);
        fs::create_dir_all(&directory)?;
        let key = format!("{:032x}", xxhash_rust::xxh3::xxh3_128(bytes));
        let destination = directory.join(format!("{key}.cache"));
        if destination.is_file() {
            return Ok(key);
        }
        let (temporary, mut file) = self.create_temporary(&directory)?;
        observe("created");
        let result = (|| {
            file.write_all(bytes)?;
            file.sync_all()?;
            observe("written");
            fs::rename(&temporary, &destination)?;
            observe("published");
            Ok(())
        })();
        drop(file);
        if let Err(error) = result {
            let _ = fs::remove_file(temporary);
            return Err(error);
        }
        self.directories.insert(directory);
        Ok(key)
    }

    #[cfg(feature = "probe")]
    pub(crate) fn probe_publication(
        &mut self,
        group: &str,
        bytes: &[u8],
        pause: Option<&str>,
    ) -> io::Result<()> {
        if pause.is_some_and(|stage| !matches!(stage, "created" | "written" | "published")) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unknown publication stage",
            ));
        }
        self.publish(group, bytes, |stage| {
            if pause == Some(stage) {
                println!("PAUSED {stage}");
                std::io::stdout().flush().expect("publication probe stdout");
                loop {
                    std::thread::park();
                }
            }
        })?;
        self.finish_batch();
        Ok(())
    }

    fn create_temporary(&mut self, directory: &Path) -> io::Result<(PathBuf, File)> {
        for _ in 0..100 {
            let path = directory.join(format!(".tmp.{}.{}", std::process::id(), self.temporary));
            self.temporary = self.temporary.wrapping_add(1);
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => return Ok((path, file)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "cache temporary names occupied",
        ))
    }

    pub(crate) fn finish_batch(&mut self) {
        for directory in self.directories.drain() {
            if let Ok(file) = File::open(directory) {
                let _ = file.sync_all();
            }
        }
    }

    pub(crate) fn maintain(&mut self, validate: impl FnMut(&[u8]) -> bool) {
        if !self.dirty
            || self
                .last_maintenance
                .is_some_and(|when| when.elapsed() < Self::MAINTENANCE_INTERVAL)
        {
            return;
        }
        self.last_maintenance = Some(Instant::now());
        self.dirty = false;
        self.prune(Self::DISK_BYTES, Self::DISK_PACKAGES, validate);
    }

    fn prune(
        &self,
        maximum_bytes: u64,
        maximum_packages: usize,
        mut validate: impl FnMut(&[u8]) -> bool,
    ) {
        let Ok(groups) = fs::read_dir(&self.root) else {
            return;
        };
        let mut packages = Vec::new();
        let mut directories = Vec::new();
        for group in groups.flatten() {
            if !group.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let directory = group.path();
            let Ok(entries) = fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(metadata) = entry.metadata() else {
                    continue;
                };
                if !metadata.is_file() {
                    continue;
                }
                let path = entry.path();
                let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                if entry.file_name().to_string_lossy().starts_with(".tmp.") {
                    if modified
                        .elapsed()
                        .is_ok_and(|age| age >= Self::TEMPORARY_AGE)
                    {
                        let _ = fs::remove_file(path);
                    }
                } else if let Some(key) = Self::package_key(&path) {
                    packages.push(Package {
                        key: key.to_owned(),
                        path,
                        bytes: metadata.len(),
                        modified,
                        live: true,
                    });
                }
            }
            directories.push(directory);
        }
        let mut bytes: u64 = packages.iter().map(|item| item.bytes).sum();
        let mut count = packages.len();
        if bytes > maximum_bytes || count > maximum_packages {
            let target_bytes = maximum_bytes.saturating_mul(4) / 5;
            let target_count = maximum_packages.saturating_mul(4) / 5;
            // Cache cleanup is approximate across processes, just as file publication is.
            for package in &mut packages {
                if bytes <= target_bytes && count <= target_count {
                    break;
                }
                let valid = self
                    .read_package(&package.path, &package.key)
                    .is_ok_and(|(_, contents)| validate(&contents));
                if !valid && Self::unlink(&package.path) {
                    package.live = false;
                    bytes = bytes.saturating_sub(package.bytes);
                    count = count.saturating_sub(1);
                }
            }
            packages.sort_by_key(|item| item.modified);
            for package in packages {
                if bytes <= target_bytes && count <= target_count {
                    break;
                }
                if package.live && Self::unlink(&package.path) {
                    bytes = bytes.saturating_sub(package.bytes);
                    count = count.saturating_sub(1);
                }
            }
        }
        for directory in directories {
            let _ = fs::remove_dir(directory);
        }
    }

    fn unlink(path: &Path) -> bool {
        fs::remove_file(path)
            .map_or_else(|error| error.kind() == io::ErrorKind::NotFound, |()| true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::fs::MetadataExt,
        sync::{Arc, Barrier, atomic::AtomicUsize},
    };

    struct Fixture {
        root: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "a64shim-storage-tests-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir_all(&root).unwrap();
            Self { root }
        }
        fn storage(&self) -> CacheStorage {
            CacheStorage::new(self.root.clone(), 1 << 20)
        }
        fn path(storage: &CacheStorage, group: &str, key: &str) -> PathBuf {
            storage.group_path(group).join(format!("{key}.cache"))
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn concurrent_publication_keeps_complete_packages_and_one_duplicate() {
        let fixture = Fixture::new();
        let ready = Arc::new(Barrier::new(8));
        std::thread::scope(|scope| {
            for index in 0..8 {
                let root = fixture.root.clone();
                let ready = Arc::clone(&ready);
                scope.spawn(move || {
                    let mut storage = CacheStorage::new(root, 1 << 20);
                    ready.wait();
                    for _ in 0..8 {
                        storage
                            .store_batch("group", b"same complete package")
                            .unwrap();
                    }
                    storage.store_batch("group", &[index; 4096]).unwrap();
                    storage.finish_batch();
                });
            }
        });
        let mut storage = fixture.storage();
        let mut seen = HashSet::new();
        storage.load_group(
            "group",
            &AtomicBool::new(false),
            |_| false,
            |key, bytes| {
                assert!(bytes == b"same complete package" || bytes.len() == 4096);
                seen.insert(key);
                true
            },
        );
        assert_eq!(seen.len(), 9);
        assert_eq!(
            fs::read_dir(storage.group_path("group")).unwrap().count(),
            9
        );
        assert_eq!(storage.root, fixture.root.join("code_cache/a64shim"));
        assert_eq!(fs::read_dir(&storage.root).unwrap().count(), 1);
    }

    #[test]
    fn temporary_corrupt_and_oversized_files_never_reach_the_reader() {
        let fixture = Fixture::new();
        let mut storage = fixture.storage();
        let good = storage.store_batch("group", b"good").unwrap();
        let bad = storage.store_batch("group", b"was complete").unwrap();
        fs::write(Fixture::path(&storage, "group", &bad), b"truncated").unwrap();
        let large = storage
            .group_path("group")
            .join(format!("{}.cache", "0".repeat(32)));
        File::create(&large)
            .unwrap()
            .set_len((1 << 20) + 1)
            .unwrap();
        let temporary = storage.group_path("group").join(".tmp.interrupted");
        fs::write(&temporary, b"partial").unwrap();
        let mut seen = Vec::new();
        storage.load_group(
            "group",
            &AtomicBool::new(false),
            |_| false,
            |key, bytes| {
                assert_eq!(bytes, b"good");
                seen.push(key);
                true
            },
        );
        assert_eq!(seen, [good]);
        assert!(!Fixture::path(&storage, "group", &bad).exists());
        assert!(!large.exists());
        assert!(temporary.exists());
    }

    #[test]
    fn opened_reader_survives_unlink_and_new_publication() {
        let fixture = Fixture::new();
        let mut storage = fixture.storage();
        let key = storage.store_batch("group", b"immutable content").unwrap();
        let path = Fixture::path(&storage, "group", &key);
        let mut reader = File::open(&path).unwrap();
        let original = reader.metadata().unwrap().ino();
        fs::remove_file(&path).unwrap();
        storage.store_batch("group", b"immutable content").unwrap();
        assert_ne!(original, fs::metadata(&path).unwrap().ino());
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"immutable content");
    }

    #[test]
    fn quota_cleanup_prefers_invalid_packages_and_reclaims_stale_temporaries() {
        let fixture = Fixture::new();
        let mut storage = fixture.storage();
        let old = storage.store_batch("group", b"old").unwrap();
        let recent = storage.store_batch("group", b"recent").unwrap();
        let invalid = storage.store_batch("group", b"invalid").unwrap();
        let ancient = SystemTime::now() - Duration::from_secs(120);
        File::open(Fixture::path(&storage, "group", &old))
            .unwrap()
            .set_modified(ancient)
            .unwrap();
        let temporary = storage.group_path("group").join(".tmp.crashed");
        let fresh = storage.group_path("group").join(".tmp.active");
        fs::write(&temporary, b"partial").unwrap();
        fs::write(&fresh, b"partial").unwrap();
        File::open(&temporary)
            .unwrap()
            .set_modified(ancient)
            .unwrap();
        storage.prune(15, 10, |bytes| bytes != b"invalid");
        assert!(Fixture::path(&storage, "group", &old).exists());
        assert!(Fixture::path(&storage, "group", &recent).exists());
        assert!(!Fixture::path(&storage, "group", &invalid).exists());
        assert!(!temporary.exists());
        assert!(fresh.exists());
        storage.prune(8, 10, |_| true);
        assert!(!Fixture::path(&storage, "group", &old).exists());
        assert!(Fixture::path(&storage, "group", &recent).exists());
    }

    #[test]
    fn first_publication_maintains_short_lived_instances_then_rate_limits_scans() {
        let fixture = Fixture::new();
        let mut storage = fixture.storage();
        storage.store_batch("group", b"first").unwrap();
        let temporary = storage.group_path("group").join(".tmp.crashed");
        let ancient = SystemTime::now() - Duration::from_secs(120);
        fs::write(&temporary, b"partial").unwrap();
        File::open(&temporary)
            .unwrap()
            .set_modified(ancient)
            .unwrap();
        storage.maintain(|_| true);
        assert!(
            !temporary.exists(),
            "first publication must trigger cleanup"
        );

        fs::write(&temporary, b"partial").unwrap();
        File::open(&temporary)
            .unwrap()
            .set_modified(ancient)
            .unwrap();
        storage.store_batch("group", b"second").unwrap();
        storage.maintain(|_| true);
        assert!(
            temporary.exists(),
            "subsequent publications are rate limited"
        );
        storage.last_maintenance = Some(Instant::now() - CacheStorage::MAINTENANCE_INTERVAL);
        storage.maintain(|_| true);
        assert!(!temporary.exists());
    }

    #[test]
    fn platform_cache_removal_is_a_miss_and_publication_recreates_the_directory() {
        let fixture = Fixture::new();
        let mut storage = fixture.storage();
        storage.store_batch("group", b"content").unwrap();
        fs::remove_dir_all(&storage.root).unwrap();
        storage.load_group(
            "group",
            &AtomicBool::new(false),
            |_| false,
            |_, _| panic!("cleared cache hit"),
        );
        storage.store_batch("group", b"content").unwrap();
        let mut imported = false;
        storage.load_group(
            "group",
            &AtomicBool::new(false),
            |_| false,
            |_, bytes| {
                imported = true;
                bytes == b"content"
            },
        );
        assert!(imported);
        // Repeat enough reads to reveal retained per-file descriptors.
        let directory = storage.group_path("group");
        for _ in 0..64 {
            storage.load_group("group", &AtomicBool::new(false), |_| false, |_, _| true);
        }
        for fd in fs::read_dir("/proc/self/fd").unwrap().flatten() {
            if let Ok(target) = fs::read_link(fd.path()) {
                assert!(
                    !target.starts_with(&directory),
                    "cache retained a content FD"
                );
            }
        }
    }
}
