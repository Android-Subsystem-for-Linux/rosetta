//! cache.db 的 SQLite 连接、完整包发布与预算回收；只由后台缓存线程调用。
#![forbid(unsafe_code)]

use rusqlite::{Connection, TransactionBehavior, params};
use std::{fs, io, path::PathBuf, time::Duration};

pub(super) struct Storage {
    wal: PathBuf,
    connection: Connection,
}

impl Storage {
    const MAX_BYTES: i64 = 256 << 20;
    const MAX_PACKAGES: i64 = 16384;
    const MAX_PACKAGE: usize = 1 << 20;
    const MAX_DATABASE: i64 = 320 << 20;
    const MAX_WAL: u64 = 16 << 20;

    pub(super) fn open(data_dir: std::path::PathBuf) -> io::Result<Self> {
        let path = data_dir.join("databases/cache.db");
        let mut wal = path.as_os_str().to_owned();
        wal.push("-wal");
        fs::create_dir_all(path.parent().expect("cache database parent"))?;
        let mut connection = Connection::open(&path).map_err(Self::error)?;
        connection
            .busy_timeout(Duration::from_millis(25))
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
        let page_size: i64 = connection
            .pragma_query_value(None, "page_size", |row| row.get(0))
            .map_err(Self::error)?;
        if page_size != 4096 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "cache page size",
            ));
        }
        connection
            .pragma_update(None, "max_page_count", Self::MAX_DATABASE / 4096)
            .map_err(Self::error)?;
        let version: u32 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(Self::error)?;
        if version == 0 {
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(Self::error)?;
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
                    "cache schema version",
                ));
            }
            transaction.commit().map_err(Self::error)?;
        } else if version != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "cache schema version",
            ));
        }
        Ok(Self {
            wal: wal.into(),
            connection,
        })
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

    fn now() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .min(i64::MAX as u128) as i64
    }

    pub(super) fn load(
        &mut self,
        group: &str,
        mut consume: impl FnMut(String, &[u8]) -> bool,
    ) -> io::Result<()> {
        let mut invalid = Vec::new();
        {
            let mut statement = self
                .connection
                .prepare("SELECT content_key, payload FROM packages WHERE group_key=?1")
                .map_err(Self::error)?;
            let rows = statement
                .query_map(params![group], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
                })
                .map_err(Self::error)?;
            for row in rows {
                let (key, payload) = row.map_err(Self::error)?;
                if key.len() != 32
                    || payload.is_empty()
                    || payload.len() > Self::MAX_PACKAGE
                    || !consume(key.clone(), &payload)
                {
                    invalid.push(key);
                }
            }
        }
        if !invalid.is_empty() {
            let transaction = self.writer()?;
            for key in invalid {
                transaction
                    .execute(
                        "DELETE FROM packages WHERE group_key=?1 AND content_key=?2",
                        params![group, key],
                    )
                    .map_err(Self::error)?;
            }
            transaction.commit().map_err(Self::error)?;
        }
        Ok(())
    }

    fn writer(&mut self) -> io::Result<rusqlite::Transaction<'_>> {
        if fs::metadata(&self.wal).is_ok_and(|metadata| metadata.len() >= Self::MAX_WAL) {
            let busy: u32 = self
                .connection
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
                .map_err(Self::error)?;
            if busy != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "cache checkpoint",
                ));
            }
        }
        self.connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(Self::error)
    }

    #[cfg(test)]
    fn crash(stage: &str) {
        if std::env::var("SHIM_CACHE_CRASH").as_deref() == Ok(stage) {
            crate::runtime::tests::kill_now();
        }
    }

    pub(super) fn store(&mut self, group: &str, key: &str, payload: &[u8]) -> io::Result<()> {
        self.store_within(group, key, payload, Self::MAX_BYTES, Self::MAX_PACKAGES)
    }

    fn store_within(
        &mut self,
        group: &str,
        key: &str,
        payload: &[u8],
        max_bytes: i64,
        max_packages: i64,
    ) -> io::Result<()> {
        if payload.is_empty() || payload.len() > Self::MAX_PACKAGE || key.len() != 32 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "cache package"));
        }
        let transaction = self.writer()?;
        #[cfg(test)]
        Self::crash("started");
        // 写入、用量与淘汰语句每次发布都执行；缓存预编译结果，不重复解析语句和触发器。
        transaction
            .prepare_cached(
                "INSERT INTO packages(group_key,content_key,payload,bytes,touched) VALUES(?1,?2,?3,?4,?5)
                 ON CONFLICT(group_key,content_key) DO UPDATE SET
                 payload=excluded.payload,bytes=excluded.bytes,touched=excluded.touched",
            )
            .and_then(|mut statement| {
                statement.execute(params![group, key, payload, payload.len() as i64, Self::now()])
            })
            .map_err(Self::error)?;
        #[cfg(test)]
        Self::crash("written");
        loop {
            let (bytes, packages): (i64, i64) = transaction
                .prepare_cached("SELECT bytes, packages FROM usage WHERE id=1")
                .and_then(|mut statement| {
                    statement.query_row([], |row| Ok((row.get(0)?, row.get(1)?)))
                })
                .map_err(Self::error)?;
            if bytes <= max_bytes && packages <= max_packages {
                break;
            }
            let removed = transaction
                .prepare_cached(
                    "DELETE FROM packages WHERE id IN (
                    SELECT id FROM packages WHERE NOT (group_key=?1 AND content_key=?2)
                    ORDER BY touched,id LIMIT 1)",
                )
                .and_then(|mut statement| statement.execute(params![group, key]))
                .map_err(Self::error)?;
            if removed == 0 {
                return Err(io::Error::new(io::ErrorKind::StorageFull, "cache eviction"));
            }
        }
        let result = transaction.commit().map_err(Self::error);
        #[cfg(test)]
        Self::crash("committed");
        result
    }

    pub(super) fn touch(&mut self, group: &str, key: &str) -> io::Result<()> {
        let transaction = self.writer()?;
        transaction
            .prepare_cached("UPDATE packages SET touched=?3 WHERE group_key=?1 AND content_key=?2")
            .and_then(|mut statement| statement.execute(params![group, key, Self::now()]))
            .map_err(Self::error)?;
        transaction.commit().map_err(Self::error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn storage() -> (PathBuf, Storage) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let directory = std::env::temp_dir().join(format!(
            "shim-cache-storage-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let storage = Storage::open(directory.clone()).unwrap();
        (directory, storage)
    }

    fn count(storage: &Storage, group: &str, key: &str) -> i64 {
        storage
            .connection
            .query_row(
                "SELECT COUNT(*) FROM packages WHERE group_key=?1 AND content_key=?2",
                params![group, key],
                |row| row.get(0),
            )
            .unwrap()
    }

    #[test]
    fn eviction_uses_row_identity_when_groups_share_a_content_key() {
        let (directory, mut storage) = storage();
        let first = "a".repeat(32);
        let second = "b".repeat(32);
        let key = "k".repeat(32);
        storage
            .store_within(&first, &key, b"first", 1024, 1)
            .unwrap();
        storage
            .store_within(&second, &key, b"second", 1024, 1)
            .unwrap();
        assert_eq!(count(&storage, &first, &key), 0);
        assert_eq!(count(&storage, &second, &key), 1);
        let (bytes, packages): (i64, i64) = storage
            .connection
            .query_row("SELECT bytes, packages FROM usage WHERE id=1", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!((bytes, packages), (6, 1));
        drop(storage);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_single_group_evicts_its_oldest_package_at_the_budget() {
        let (directory, mut storage) = storage();
        let group = "a".repeat(32);
        let old = "o".repeat(32);
        let new = "n".repeat(32);
        storage.store_within(&group, &old, b"old", 1024, 1).unwrap();
        storage.store_within(&group, &new, b"new", 1024, 1).unwrap();
        assert_eq!(count(&storage, &group, &old), 0);
        assert_eq!(count(&storage, &group, &new), 1);
        drop(storage);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn replacing_a_package_tracks_growth_and_shrinkage_without_changing_count() {
        let (directory, mut storage) = storage();
        let group = "a".repeat(32);
        let key = "k".repeat(32);
        for payload in [b"old".as_slice(), b"larger-package", b"x"] {
            storage.store(&group, &key, payload).unwrap();
            let (bytes, packages, actual_bytes, actual_packages): (i64, i64, i64, i64) = storage
                .connection
                .query_row(
                    "SELECT bytes, packages, (SELECT SUM(bytes) FROM packages),
                     (SELECT COUNT(*) FROM packages) FROM usage WHERE id=1",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .unwrap();
            assert_eq!((bytes, packages), (payload.len() as i64, 1));
            assert_eq!((bytes, packages), (actual_bytes, actual_packages));
            let mut loaded = Vec::new();
            storage
                .load(&group, |_, bytes| {
                    loaded.push(bytes.to_vec());
                    true
                })
                .unwrap();
            assert_eq!(loaded, [payload]);
        }
        drop(storage);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn replacing_a_package_evicts_at_the_new_size_and_rolls_back_if_it_cannot_fit() {
        let (directory, mut storage) = storage();
        let group = "a".repeat(32);
        let old = "o".repeat(32);
        let key = "k".repeat(32);
        storage.store_within(&group, &old, b"old", 10, 2).unwrap();
        storage.store_within(&group, &key, b"new", 10, 2).unwrap();
        storage
            .store_within(&group, &key, b"12345678", 10, 2)
            .unwrap();
        assert_eq!(count(&storage, &group, &old), 0);
        assert_eq!(count(&storage, &group, &key), 1);
        let error = storage
            .store_within(&group, &key, b"cannot-fit!", 10, 2)
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        let mut loaded = Vec::new();
        storage
            .load(&group, |_, bytes| {
                loaded.push(bytes.to_vec());
                true
            })
            .unwrap();
        assert_eq!(loaded, [b"12345678"]);
        let usage: (i64, i64) = storage
            .connection
            .query_row("SELECT bytes, packages FROM usage WHERE id=1", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(usage, (8, 1));
        storage.store_within(&group, &key, b"x", 10, 2).unwrap();
        storage
            .store_within(&group, &old, b"123456789", 10, 2)
            .unwrap();
        assert_eq!(count(&storage, &group, &key), 1);
        assert_eq!(count(&storage, &group, &old), 1);
        drop(storage);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn database_full_rolls_back_the_new_package_and_shared_usage() {
        let (directory, mut storage) = storage();
        let group = "a".repeat(32);
        let old = "o".repeat(32);
        let new = "n".repeat(32);
        storage.store(&group, &old, b"old").unwrap();
        let pages: i64 = storage
            .connection
            .pragma_query_value(None, "page_count", |row| row.get(0))
            .unwrap();
        storage
            .connection
            .pragma_update(None, "max_page_count", pages)
            .unwrap();
        let error = storage
            .store(&group, &new, &vec![0x5a; 128 * 1024])
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull, "{error}");
        assert_eq!(count(&storage, &group, &old), 1);
        assert_eq!(count(&storage, &group, &new), 0);
        let (bytes, packages): (i64, i64) = storage
            .connection
            .query_row("SELECT bytes, packages FROM usage WHERE id=1", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!((bytes, packages), (3, 1));
        drop(storage);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn crash_child() {
        let Ok(directory) = std::env::var("SHIM_CACHE_CRASH_DIR") else {
            return;
        };
        let group = "a".repeat(32);
        let key = "n".repeat(32);
        let mut storage = Storage::open(PathBuf::from(directory)).unwrap();
        storage.store(&group, &key, b"new-package").unwrap();
    }

    #[test]
    fn sigkill_at_each_transaction_stage_leaves_only_complete_packages() {
        use std::os::unix::process::ExitStatusExt;
        for stage in ["started", "written", "committed"] {
            let (directory, storage) = storage();
            let group = "a".repeat(32);
            let old = "o".repeat(32);
            let new = "n".repeat(32);
            let mut storage = storage;
            storage.store(&group, &old, b"old").unwrap();
            drop(storage);
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "runtime::cache::storage::tests::crash_child",
                    "--test-threads=1",
                    "--nocapture",
                ])
                .env("SHIM_CACHE_CRASH", stage)
                .env("SHIM_CACHE_CRASH_DIR", &directory)
                .output()
                .unwrap();
            assert_eq!(output.status.signal(), Some(9), "{stage}: {output:?}");
            let storage = Storage::open(directory.clone()).unwrap();
            let integrity: String = storage
                .connection
                .query_row("PRAGMA integrity_check", [], |row| row.get(0))
                .unwrap();
            assert_eq!(integrity, "ok");
            assert_eq!(count(&storage, &group, &old), 1, "{stage}");
            let committed = stage == "committed";
            assert_eq!(
                count(&storage, &group, &new),
                i64::from(committed),
                "{stage}"
            );
            let (bytes, packages): (i64, i64) = storage
                .connection
                .query_row("SELECT bytes, packages FROM usage WHERE id=1", [], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .unwrap();
            assert_eq!(
                (bytes, packages),
                (
                    if committed { 14 } else { 3 },
                    if committed { 2 } else { 1 }
                ),
                "{stage}"
            );
            if committed {
                let payload: Vec<u8> = storage
                    .connection
                    .query_row(
                        "SELECT payload FROM packages WHERE group_key=?1 AND content_key=?2",
                        params![group, new],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(payload, b"new-package");
            }
            drop(storage);
            std::fs::remove_dir_all(directory).unwrap();
        }
    }
}
