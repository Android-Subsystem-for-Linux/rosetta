//! App 共享的 SQLite BLOB 缓存。连接、事务和 I/O 只属于 a64-cache 后台。
#![forbid(unsafe_code)]

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime},
};

pub(crate) struct CacheStorage {
    path: PathBuf,
    wal: PathBuf,
    connection: Option<Connection>,
    retry_open: Option<Instant>,
    maximum_package: usize,
    maximum_bytes: u64,
    maximum_packages: usize,
    wal_limit: u64,
}

impl CacheStorage {
    const DISK_BYTES: u64 = 256 << 20;
    const DISK_PACKAGES: usize = 16384;
    const PAGE_BYTES: u64 = 4096;
    const DATABASE_BYTES: u64 = 320 << 20;
    const WAL_BYTES: u64 = 16 << 20;
    const BATCH_BYTES: usize = 4 << 20;
    const PAGE_PACKAGES: usize = 32;
    const BUSY_TIMEOUT: Duration = Duration::from_millis(25);

    pub(crate) fn new(data_dir: PathBuf, maximum_package: usize) -> Self {
        let path = data_dir.join("databases/cache.db");
        let mut wal = path.as_os_str().to_owned();
        wal.push("-wal");
        Self {
            path,
            wal: wal.into(),
            connection: None,
            retry_open: None,
            maximum_package,
            maximum_bytes: Self::DISK_BYTES,
            maximum_packages: Self::DISK_PACKAGES,
            wal_limit: Self::WAL_BYTES,
        }
    }

    fn error(error: rusqlite::Error) -> io::Error {
        let kind = match error.sqlite_error_code() {
            Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked) => {
                io::ErrorKind::WouldBlock
            }
            Some(rusqlite::ErrorCode::DiskFull) => io::ErrorKind::StorageFull,
            Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase) => {
                io::ErrorKind::InvalidData
            }
            _ => io::ErrorKind::Other,
        };
        io::Error::new(kind, error)
    }

    fn open(path: &Path) -> io::Result<Connection> {
        fs::create_dir_all(path.parent().expect("cache database directory"))?;
        let mut connection = Connection::open(path).map_err(Self::error)?;
        connection
            .busy_timeout(Self::BUSY_TIMEOUT)
            .map_err(Self::error)?;
        connection
            .execute_batch(
                "PRAGMA page_size=4096; PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL; PRAGMA auto_vacuum=NONE;
             PRAGMA cache_size=-2048; PRAGMA cache_spill=OFF;
             PRAGMA secure_delete=OFF; PRAGMA wal_autocheckpoint=1024;
             PRAGMA journal_size_limit=16777216;",
            )
            .map_err(Self::error)?;
        let page_size: u32 = connection
            .pragma_query_value(None, "page_size", |row| row.get(0))
            .map_err(Self::error)?;
        if u64::from(page_size) != Self::PAGE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid cache page size",
            ));
        }
        connection
            .pragma_update(
                None,
                "max_page_count",
                (Self::DATABASE_BYTES / Self::PAGE_BYTES) as i64,
            )
            .map_err(Self::error)?;
        let maximum_pages: u32 = connection
            .pragma_query_value(None, "max_page_count", |row| row.get(0))
            .map_err(Self::error)?;
        if u64::from(maximum_pages) * Self::PAGE_BYTES != Self::DATABASE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "cache database exceeds page budget",
            ));
        }
        let version: u32 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(Self::error)?;
        if version == 0 {
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(Self::error)?;
            // Another opener may have initialized the schema while this one waited.
            let version: u32 = transaction
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .map_err(Self::error)?;
            if version == 0 {
                transaction
                    .execute_batch(include_str!("cache.sql"))
                    .map_err(Self::error)?;
            } else if version != 1 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unknown cache schema",
                ));
            }
            transaction.commit().map_err(Self::error)?;
        } else if version != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unknown cache schema",
            ));
        }
        Ok(connection)
    }

    fn connection(&mut self) -> io::Result<&mut Connection> {
        if self.connection.is_none() {
            if self.retry_open.is_some_and(|when| Instant::now() < when) {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "cache open backoff",
                ));
            }
            match Self::open(&self.path) {
                Ok(connection) => {
                    self.connection = Some(connection);
                    self.retry_open = None;
                }
                Err(error) => {
                    self.retry_open = Some(Instant::now() + Duration::from_secs(1));
                    return Err(error);
                }
            }
        }
        Ok(self.connection.as_mut().expect("cache connection"))
    }

    fn wal_bytes(path: &Path) -> io::Result<u64> {
        match fs::metadata(path) {
            Ok(metadata) => Ok(metadata.len()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
            Err(error) => Err(error),
        }
    }

    fn writer(&mut self) -> io::Result<Transaction<'_>> {
        self.connection()?;
        if Self::wal_bytes(&self.wal)? >= self.wal_limit {
            let busy: u32 = self
                .connection()?
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
                .map_err(Self::error)?;
            if busy != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "cache checkpoint busy",
                ));
            }
        }
        let transaction = self
            .connection
            .as_mut()
            .expect("cache connection")
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(Self::error)?;
        // The SQLite writer lock serializes this check across all executors, including touches.
        if Self::wal_bytes(&self.wal)? >= self.wal_limit {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "cache WAL budget reached",
            ));
        }
        // With cache_spill=OFF each dirty page is appended at most once at commit. The
        // WAL can exceed the admission threshold by one transaction, bounded by max_page_count.
        Ok(transaction)
    }

    fn now() -> i64 {
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .min(i64::MAX as u128) as i64
    }

    fn key(bytes: &[u8]) -> String {
        format!("{:032x}", xxhash_rust::xxh3::xxh3_128(bytes))
    }

    pub(crate) fn load_group(
        &mut self,
        group: &str,
        stop: &AtomicBool,
        loaded: impl FnMut(&str) -> bool,
        consume: impl FnMut(String, &[u8]) -> bool,
    ) {
        if let Err(error) = self.read_group(group, stop, loaded, consume, true) {
            log::debug!("cache lookup skipped: {error}");
        }
    }

    fn read_group(
        &mut self,
        group: &str,
        stop: &AtomicBool,
        mut loaded: impl FnMut(&str) -> bool,
        mut consume: impl FnMut(String, &[u8]) -> bool,
        record_reads: bool,
    ) -> io::Result<()> {
        let group = Self::key(group.as_bytes());
        let mut cursor = String::new();
        loop {
            if stop.load(Ordering::Acquire) {
                return Ok(());
            }
            let keys = {
                let mut query = self.connection()?.prepare_cached(
                    "SELECT content_key FROM packages WHERE group_key=?1 AND content_key>?2 ORDER BY content_key LIMIT ?3",
                ).map_err(Self::error)?;
                query
                    .query_map(params![group, cursor, Self::PAGE_PACKAGES as i64], |row| {
                        row.get::<_, String>(0)
                    })
                    .map_err(Self::error)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(Self::error)?
            };
            if keys.is_empty() {
                return Ok(());
            }
            cursor.clone_from(keys.last().expect("cache page"));
            let mut touched = Vec::new();
            let mut invalid = Vec::new();
            for key in keys {
                if stop.load(Ordering::Acquire) {
                    return Ok(());
                }
                if loaded(&key) {
                    continue;
                }
                let maximum = self.maximum_package as i64;
                // Release the read statement before hashing, decoding or taking the prepared mutex.
                let payload: Option<Option<Vec<u8>>> = self.connection()?.query_row(
                    "SELECT CASE WHEN length(payload) BETWEEN 1 AND ?3 THEN payload END FROM packages WHERE group_key=?1 AND content_key=?2",
                    params![group, key, maximum], |row| row.get(0),
                ).optional().map_err(Self::error)?;
                match payload {
                    Some(Some(bytes))
                        if Self::key(&bytes) == key && consume(key.clone(), &bytes) =>
                    {
                        touched.push(key);
                    }
                    Some(_) => invalid.push(key),
                    None => {}
                }
            }
            if record_reads && (!touched.is_empty() || !invalid.is_empty()) {
                // Bookkeeping failure cannot discard an already completed import.
                let _ = self.record_reads(&group, touched, invalid);
            }
        }
    }

    #[cfg(any(test, feature = "probe"))]
    pub(crate) fn probe_load_group(
        &mut self,
        group: &str,
        consume: impl FnMut(String, &[u8]) -> bool,
    ) {
        // An observer must not initialize the schema or compete with the first publication.
        let Ok(connection) = Connection::open_with_flags(
            &self.path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) else {
            return;
        };
        self.connection = Some(connection);
        let _ = self.read_group(group, &AtomicBool::new(false), |_| false, consume, false);
    }

    fn record_reads(
        &mut self,
        group: &str,
        touched: Vec<String>,
        invalid: Vec<String>,
    ) -> io::Result<()> {
        let transaction = self.writer()?;
        let now = Self::now();
        for key in touched {
            transaction.execute(
                "UPDATE packages SET touched=?3 WHERE group_key=?1 AND content_key=?2 AND touched<=?4",
                params![group, key, now, now.saturating_sub(1000)],
            ).map_err(Self::error)?;
        }
        for key in invalid {
            transaction
                .execute(
                    "DELETE FROM packages WHERE group_key=?1 AND content_key=?2",
                    params![group, key],
                )
                .map_err(Self::error)?;
        }
        transaction.commit().map_err(Self::error)
    }

    pub(crate) fn store_batch(
        &mut self,
        packages: &[(String, Vec<u8>)],
    ) -> io::Result<Vec<String>> {
        self.publish(packages, |_| {})
    }

    fn publish(
        &mut self,
        packages: &[(String, Vec<u8>)],
        mut observe: impl FnMut(&str),
    ) -> io::Result<Vec<String>> {
        if packages.len() > 64
            || packages
                .iter()
                .any(|(_, bytes)| bytes.is_empty() || bytes.len() > self.maximum_package)
            || packages.iter().map(|(_, bytes)| bytes.len()).sum::<usize>() > Self::BATCH_BYTES
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "oversized cache batch",
            ));
        }
        let maximum_bytes = self.maximum_bytes as i64;
        let maximum_packages = self.maximum_packages as i64;
        let transaction = self.writer()?;
        observe("started");
        let now = Self::now();
        let mut keys = Vec::with_capacity(packages.len());
        for (group, bytes) in packages {
            if bytes.len() as i64 > maximum_bytes || maximum_packages == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "cache package exceeds quota",
                ));
            }
            let group = Self::key(group.as_bytes());
            let key = Self::key(bytes);
            let exists: bool = transaction
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM packages WHERE group_key=?1 AND content_key=?2)",
                    params![group, key],
                    |row| row.get(0),
                )
                .map_err(Self::error)?;
            if exists {
                transaction.execute(
                    "UPDATE packages SET touched=?3 WHERE group_key=?1 AND content_key=?2 AND touched<=?4",
                    params![group, key, now, now.saturating_sub(1000)],
                ).map_err(Self::error)?;
            } else {
                let (mut used, mut count): (i64, i64) = transaction
                    .query_row("SELECT bytes, packages FROM usage WHERE id=1", [], |row| {
                        Ok((row.get(0)?, row.get(1)?))
                    })
                    .map_err(Self::error)?;
                while used + bytes.len() as i64 > maximum_bytes || count >= maximum_packages {
                    let victims = {
                        let mut query = transaction
                            .prepare_cached(
                                "SELECT id, bytes FROM packages ORDER BY touched, id LIMIT 64",
                            )
                            .map_err(Self::error)?;
                        query
                            .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))
                            .map_err(Self::error)?
                            .collect::<rusqlite::Result<Vec<_>>>()
                            .map_err(Self::error)?
                    };
                    if victims.is_empty() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "invalid cache accounting",
                        ));
                    }
                    for (id, size) in victims {
                        transaction
                            .execute("DELETE FROM packages WHERE id=?1", [id])
                            .map_err(Self::error)?;
                        used -= size;
                        count -= 1;
                        if used + bytes.len() as i64 <= maximum_bytes && count < maximum_packages {
                            break;
                        }
                    }
                }
                transaction.execute(
                    "INSERT INTO packages(group_key, content_key, payload, bytes, touched) VALUES(?1,?2,?3,?4,?5)",
                    params![group, key, bytes, bytes.len() as i64, now],
                ).map_err(Self::error)?;
            }
            keys.push(key);
        }
        observe("written");
        transaction.commit().map_err(Self::error)?;
        observe("committed");
        Ok(keys)
    }

    #[cfg(feature = "probe")]
    pub(crate) fn probe_publication(
        &mut self,
        group: &str,
        bytes: &[u8],
        pause: Option<&str>,
    ) -> io::Result<()> {
        use std::io::Write;
        if pause.is_some_and(|stage| !matches!(stage, "started" | "written" | "committed")) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unknown publication stage",
            ));
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let result = self.publish(&[(group.to_owned(), bytes.to_vec())], |stage| {
                if pause == Some(stage) {
                    println!("PAUSED {stage}");
                    std::io::stdout().flush().expect("publication probe stdout");
                    loop {
                        std::thread::park();
                    }
                }
            });
            match result {
                Err(error)
                    if error.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(4));
                }
                result => return result.map(|_| ()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier, atomic::AtomicUsize};

    struct Fixture {
        root: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "a64shim-db-tests-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&root).unwrap();
            Self { root }
        }
        fn storage(&self) -> CacheStorage {
            CacheStorage::new(self.root.clone(), 1 << 20)
        }
        fn put(storage: &mut CacheStorage, group: &str, bytes: &[u8]) -> String {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                match storage.store_batch(&[(group.to_owned(), bytes.to_vec())]) {
                    Ok(keys) => return keys[0].clone(),
                    Err(error)
                        if error.kind() == io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(4));
                    }
                    Err(error) => panic!("cache save: {error}"),
                }
            }
        }
        fn accounting(storage: &mut CacheStorage) -> (i64, i64) {
            let transaction = storage
                .connection()
                .unwrap()
                .unchecked_transaction()
                .unwrap();
            let db = &transaction;
            let actual: (i64, i64) = db
                .query_row(
                    "SELECT coalesce(sum(length(payload)),0), count(*) FROM packages",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            let recorded = db
                .query_row("SELECT bytes, packages FROM usage WHERE id=1", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .unwrap();
            assert_eq!(actual, recorded);
            transaction.commit().unwrap();
            actual
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn concurrent_connections_share_atomic_quota_and_deduplicate() {
        let fixture = Fixture::new();
        let barrier = Arc::new(Barrier::new(8));
        std::thread::scope(|scope| {
            for writer in 0..8 {
                let mut storage = fixture.storage();
                storage.maximum_bytes = 64 << 10;
                storage.maximum_packages = 12;
                let barrier = Arc::clone(&barrier);
                scope.spawn(move || {
                    barrier.wait();
                    for index in 0..32 {
                        let mut bytes = vec![writer; 8192];
                        bytes[0] = index;
                        Fixture::put(&mut storage, "shared", &bytes);
                        let (used, count) = Fixture::accounting(&mut storage);
                        assert!(used <= 64 << 10 && count <= 12);
                    }
                });
            }
        });
        let mut storage = fixture.storage();
        let key = Fixture::put(&mut storage, "duplicate", b"same bytes");
        let before = Fixture::accounting(&mut storage);
        assert_eq!(Fixture::put(&mut storage, "duplicate", b"same bytes"), key);
        assert_eq!(Fixture::accounting(&mut storage), before);
        assert_eq!(storage.path, fixture.root.join("databases/cache.db"));
        assert!(!fixture.root.join("code_cache").exists());
    }

    #[test]
    fn eviction_uses_index_and_retains_recently_imported_package() {
        let fixture = Fixture::new();
        let mut storage = fixture.storage();
        storage.maximum_packages = 2;
        let first = Fixture::put(&mut storage, "first", b"first");
        Fixture::put(&mut storage, "second", b"second");
        storage
            .connection()
            .unwrap()
            .execute(
                "UPDATE packages SET touched=CASE WHEN content_key=?1 THEN 1 ELSE 2 END",
                [&first],
            )
            .unwrap();
        storage.load_group(
            "first",
            &AtomicBool::new(false),
            |_| false,
            |_, bytes| bytes == b"first",
        );
        Fixture::put(&mut storage, "third", b"third");
        let db = storage.connection().unwrap();
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM packages WHERE group_key=?1",
                [CacheStorage::key(b"second")],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        let plan: String = db
            .query_row(
                "EXPLAIN QUERY PLAN SELECT id, bytes FROM packages ORDER BY touched, id LIMIT 64",
                [],
                |r| r.get(3),
            )
            .unwrap();
        assert!(plan.contains("eviction"), "{plan}");
        let plan: String = db.query_row("EXPLAIN QUERY PLAN SELECT content_key FROM packages WHERE group_key=?1 AND content_key>?2 ORDER BY content_key LIMIT 32", params!["group", ""], |r| r.get(3)).unwrap();
        assert!(
            plan.contains("SEARCH") && !plan.contains("TEMP B-TREE"),
            "{plan}"
        );
        assert_eq!(Fixture::accounting(&mut storage), (10, 2));
    }

    #[test]
    fn paged_import_closes_read_transaction_before_consuming_owned_blob() {
        let fixture = Fixture::new();
        let mut storage = fixture.storage();
        for index in 0..70 {
            Fixture::put(&mut storage, "group", &[index; 64]);
        }
        let mut other = fixture.storage();
        let mut imported = 0;
        storage.load_group(
            "group",
            &AtomicBool::new(false),
            |_| false,
            |_, bytes| {
                assert_eq!(bytes.len(), 64);
                let busy: u32 = other
                    .connection()
                    .unwrap()
                    .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(busy, 0, "import held a SQLite read transaction");
                imported += 1;
                true
            },
        );
        assert_eq!(imported, 70);
        storage.load_group(
            "group",
            &AtomicBool::new(false),
            |_| true,
            |_, _| panic!("loaded package read again"),
        );
    }

    #[test]
    fn invalid_content_and_oversized_blobs_are_removed_without_import() {
        let fixture = Fixture::new();
        let mut storage = fixture.storage();
        let bad = Fixture::put(&mut storage, "group", b"was valid");
        storage
            .connection()
            .unwrap()
            .execute(
                "UPDATE packages SET payload=?2 WHERE content_key=?1",
                params![bad, b"corrupted".as_slice()],
            )
            .unwrap();
        Fixture::put(&mut storage, "group", &[0; 128]);
        storage.maximum_package = 64;
        storage.load_group(
            "group",
            &AtomicBool::new(false),
            |_| false,
            |_, _| panic!("invalid content imported"),
        );
        assert_eq!(Fixture::accounting(&mut storage), (0, 0));
        Fixture::put(&mut storage, "group", b"bad bundle");
        storage.load_group("group", &AtomicBool::new(false), |_| false, |_, _| false);
        assert_eq!(Fixture::accounting(&mut storage), (0, 0));
        assert_eq!(
            storage
                .store_batch(&[("group".into(), vec![0; 65])])
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn sqlite_full_rolls_back_payload_eviction_and_accounting_together() {
        let fixture = Fixture::new();
        let mut storage = fixture.storage();
        Fixture::put(&mut storage, "group", b"keep me");
        storage.maximum_packages = 1;
        let db = storage.connection().unwrap();
        let pages: u32 = db
            .pragma_query_value(None, "page_count", |r| r.get(0))
            .unwrap();
        db.pragma_update(None, "max_page_count", pages).unwrap();
        let error = storage
            .store_batch(&[("group".into(), vec![0; 1 << 20])])
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        assert_eq!(Fixture::accounting(&mut storage), (7, 1));
        storage.load_group(
            "group",
            &AtomicBool::new(false),
            |_| false,
            |_, bytes| {
                assert_eq!(bytes, b"keep me");
                true
            },
        );
    }

    #[test]
    fn pinned_reader_stops_wal_growth_then_writes_resume_after_checkpoint() {
        let fixture = Fixture::new();
        let mut storage = fixture.storage();
        Fixture::put(&mut storage, "group", b"initial");
        storage.wal_limit = 64 << 10;
        let reader = CacheStorage::open(&storage.path).unwrap();
        reader
            .execute_batch("BEGIN; SELECT count(*) FROM packages;")
            .unwrap();
        let mut blocked = false;
        for index in 0..16 {
            match storage.store_batch(&[("group".into(), vec![index; 32 << 10])]) {
                Ok(_) => {}
                Err(error) => {
                    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
                    blocked = true;
                    break;
                }
            }
        }
        assert!(blocked);
        let size = CacheStorage::wal_bytes(&storage.wal).unwrap();
        let before = Fixture::accounting(&mut storage);
        for _ in 0..8 {
            assert_eq!(
                storage
                    .store_batch(&[("group".into(), vec![99; 32 << 10])])
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::WouldBlock
            );
            assert_eq!(CacheStorage::wal_bytes(&storage.wal).unwrap(), size);
        }
        assert_eq!(Fixture::accounting(&mut storage), before);
        reader.execute_batch("COMMIT").unwrap();
        Fixture::put(&mut storage, "group", b"resumed");
        assert!(CacheStorage::wal_bytes(&storage.wal).unwrap() < size);
    }

    #[test]
    fn deleted_pages_are_reused_without_vacuum_and_code_cache_clear_is_irrelevant() {
        let fixture = Fixture::new();
        let mut storage = fixture.storage();
        for index in 0..64 {
            Fixture::put(&mut storage, "group", &[index; 8192]);
        }
        let pages: u32 = storage
            .connection()
            .unwrap()
            .pragma_query_value(None, "page_count", |r| r.get(0))
            .unwrap();
        let transaction = storage.writer().unwrap();
        transaction.execute_batch("DELETE FROM packages;").unwrap();
        transaction.commit().unwrap();
        assert_eq!(Fixture::accounting(&mut storage), (0, 0));
        for index in 0..64 {
            Fixture::put(&mut storage, "group", &[index; 8192]);
        }
        assert_eq!(
            storage
                .connection()
                .unwrap()
                .pragma_query_value(None, "page_count", |r| r.get::<_, u32>(0))
                .unwrap(),
            pages
        );
        fs::create_dir_all(fixture.root.join("code_cache")).unwrap();
        fs::remove_dir_all(fixture.root.join("code_cache")).unwrap();
        drop(storage);
        assert_eq!(Fixture::accounting(&mut fixture.storage()), (64 * 8192, 64));
    }

    #[test]
    fn unavailable_or_unknown_database_is_a_miss_without_replacing_live_files() {
        let fixture = Fixture::new();
        fs::write(fixture.root.join("databases"), b"not a directory").unwrap();
        let mut storage = fixture.storage();
        storage.load_group(
            "group",
            &AtomicBool::new(false),
            |_| false,
            |_, _| panic!("unavailable cache hit"),
        );
        assert!(
            storage
                .store_batch(&[("group".into(), b"bytes".to_vec())])
                .is_err()
        );
        fs::remove_file(fixture.root.join("databases")).unwrap();
        let mut storage = fixture.storage();
        storage
            .connection()
            .unwrap()
            .pragma_update(None, "user_version", 99)
            .unwrap();
        assert_eq!(
            CacheStorage::open(&storage.path).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            storage
                .connection()
                .unwrap()
                .pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))
                .unwrap(),
            99
        );
    }
}
