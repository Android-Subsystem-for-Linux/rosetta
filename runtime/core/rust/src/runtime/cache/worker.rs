//! `SHC3` 持久缓存后台写入线程：批量编码、目录 `flock` 串行化与只读视图追平。

use super::{
    codec::encode_envelope,
    store::{Budget, MAX_PACKAGE, MappedStore, StoreWriter},
};
use crate::backend::CachedPackage;
use rustix::fs::{FlockOperation, flock};
use std::{
    fs::{self, File},
    io,
    os::unix::fs::MetadataExt,
    path::Path,
    sync::{RwLock, mpsc},
};

const WRITE_BATCH_MAX: usize = 32;
const LOCK_REOPEN_LIMIT: usize = 8;

pub(super) enum Command {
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

fn refresh_reader(
    directory: &Path,
    budget: Budget,
    writer_meta: (u64, u64),
    reader: &RwLock<Option<MappedStore>>,
) {
    if let Ok(mut guard) = reader.write() {
        let needs_reopen = guard.as_ref().is_none_or(|ro| ro.meta_id() != writer_meta);
        if needs_reopen {
            if let Ok(Some(fresh)) = MappedStore::open_readonly(directory, budget) {
                *guard = Some(fresh);
            }
        } else if let Some(ro) = guard.as_mut()
            && ro.needs_remap()
        {
            let _ = ro.remap();
        }
    }
}

fn append_batch(
    directory: &Path,
    budget: Budget,
    lock: &mut File,
    writer: &mut Option<StoreWriter>,
    reader: &RwLock<Option<MappedStore>>,
    batch: &[(u128, u64, Vec<u8>)],
) -> io::Result<()> {
    lock_directory(directory, lock)?;
    let result = (|| {
        if writer.is_none() {
            *writer = Some(StoreWriter::open(directory, budget)?);
        }
        if let Some(store) = writer.as_mut() {
            store.append_batch(batch)?;
            refresh_reader(directory, budget, store.meta_id(), reader);
        }
        Ok(())
    })();
    let _ = flock(&*lock, FlockOperation::Unlock);
    result
}

pub(super) fn run(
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
    let mut writer: Option<StoreWriter> = None;
    if let Some(file) = lock.as_mut()
        && lock_directory(directory, file).is_ok()
    {
        match StoreWriter::open(directory, budget) {
            Ok(opened) => {
                let writer_meta = opened.meta_id();
                writer = Some(opened);
                refresh_reader(directory, budget, writer_meta, reader);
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
        let mut end = collect_command(first, &mut pending);
        while matches!(end, BatchEnd::Continue) && pending.len() < WRITE_BATCH_MAX {
            match receiver.try_recv() {
                Ok(command) => end = collect_command(command, &mut pending),
                Err(_) => break,
            }
        }
        if !pending.is_empty()
            && let Some(file) = lock.as_mut()
        {
            let encoded = encode_batch(&mut pending);
            if !encoded.is_empty()
                && let Err(error) =
                    append_batch(directory, budget, file, &mut writer, reader, &encoded)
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
