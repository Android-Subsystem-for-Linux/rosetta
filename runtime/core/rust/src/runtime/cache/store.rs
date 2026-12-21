//! `SHC3` 两代共享 `mmap` 追加存储：单一单调 `current_gen` 协议、零拷贝数据映射与无锁读者热路径。
//!
//! 每组编译条件目录包含：
//! - `lock`：写者排他 `flock` 文件；
//! - `meta`：4 KiB 共享页，记录魔数与单调递增的 `current_gen`（上一代恒为 `current_gen - 1`）；
//! - `<gen>.table`：64 B 代头（含每代单调只增的 `data_tail`、`count`、`slot_mask`）+ 定长 32 B
//!   开放寻址槽数组，跨进程共享同一份内核页缓存；
//! - `<gen>.data`：严格只追加数据文件，只读映射至半代容量上限，读路径按 `data_tail` 零拷贝切片。
#![forbid(unsafe_code)]

mod generation;

#[cfg(not(test))]
use generation::Generation;
use generation::WriteGeneration;
pub(super) use generation::{Budget, MAX_PACKAGE};
#[cfg(test)]
pub(super) use generation::{Generation, HEADER_BYTES};

use super::mmap::{META_FILE_BYTES, MetaView};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

const META_MAGIC: u64 = u64::from_le_bytes(*b"SHC3META");

fn meta_path(directory: &Path) -> PathBuf {
    directory.join("meta")
}

fn prune_stale_files(directory: &Path, oldest_keep: u64) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let name = entry?.file_name();
        let Some((number, suffix)) = name.to_str().and_then(|name| name.split_once('.')) else {
            continue;
        };
        if matches!(suffix, "table" | "data" | "index")
            && let Ok(gen_num) = number.parse::<u64>()
            && gen_num < oldest_keep
        {
            Generation::remove(directory, gen_num)?;
        }
    }
    Ok(())
}

/// 一组编译条件的跨进程共享只读 `mmap` 视图（当前代 + 可选上一代）。
pub(super) struct MappedStore {
    directory: PathBuf,
    budget: Budget,
    meta: MetaView,
    meta_id: (u64, u64),
    mapped_gen: u64,
    current: Generation,
    previous: Option<Generation>,
}

impl MappedStore {
    pub(super) fn meta_stat(directory: &Path) -> Option<(u64, u64)> {
        let stat = fs::metadata(meta_path(directory)).ok()?;
        Some((stat.dev(), stat.ino()))
    }

    pub(super) fn open_lock(directory: &Path) -> io::Result<File> {
        fs::create_dir_all(directory)?;
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join("lock"))
    }

    /// 读者同步打开：若目录或 `meta` 尚未初始化返回 `Ok(None)`，绝不扫描历史索引。
    pub(super) fn open_readonly(directory: &Path, budget: Budget) -> io::Result<Option<Self>> {
        let meta_file = match File::open(meta_path(directory)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let stat = meta_file.metadata()?;
        let meta_id = (stat.dev(), stat.ino());
        let Ok(meta) = MetaView::map(&meta_file, false) else {
            return Ok(None);
        };
        let page = meta.page();
        if page.magic.load(Ordering::Acquire) != META_MAGIC {
            return Ok(None);
        }
        let current_gen = page.current_gen.load(Ordering::Acquire);
        if current_gen == 0 {
            return Ok(None);
        }
        let Some(current) = Generation::open_readonly(directory, current_gen, budget)? else {
            return Ok(None);
        };
        let previous_gen = current_gen.saturating_sub(1);
        let previous = if previous_gen > 0 {
            Generation::open_readonly(directory, previous_gen, budget)?
        } else {
            None
        };
        Ok(Some(Self {
            directory: directory.to_path_buf(),
            budget,
            meta,
            meta_id,
            mapped_gen: current_gen,
            current,
            previous,
        }))
    }

    /// 零 syscall 检测其他进程是否已完成代际轮换或重建。
    #[inline]
    pub(super) fn needs_remap(&self) -> bool {
        self.meta.page().current_gen.load(Ordering::Acquire) != self.mapped_gen
    }

    pub(super) fn meta_id(&self) -> (u64, u64) {
        self.meta_id
    }

    /// 在短写锁下追平最新代际只读映射。
    pub(super) fn remap(&mut self) -> io::Result<()> {
        if !self.needs_remap() {
            return Ok(());
        }
        if let Some(fresh) = Self::open_readonly(&self.directory, self.budget)? {
            *self = fresh;
        }
        Ok(())
    }

    /// 无锁精确查表（当前代优先，再查上一代），返回零拷贝信封切片与是否来自上一代。
    pub(super) fn find_exact(&self, exact_key: u128, fast_key: u64) -> Option<(&[u8], bool)> {
        if let Some(payload) = self.current.find_exact(exact_key, fast_key) {
            return Some((payload, false));
        }
        self.previous
            .as_ref()
            .and_then(|prev| prev.find_exact(exact_key, fast_key))
            .map(|payload| (payload, true))
    }

    /// 无锁预扫描快速查表：依次遍历当前代与上一代中匹配 `fast_key` 的候选记录。
    pub(super) fn for_each_fast(&self, fast_key: u64, mut visit: impl FnMut(u128, &[u8], bool)) {
        self.current
            .for_each_fast(fast_key, &mut |key, payload| visit(key, payload, false));
        if let Some(prev) = self.previous.as_ref() {
            prev.for_each_fast(fast_key, &mut |key, payload| visit(key, payload, true));
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.current.count() + self.previous.as_ref().map_or(0, Generation::count)
    }
}

/// 后台写者专用存储句柄：仅映射 `meta`（4 KiB）与 `current.table`（16 MiB），
/// 数据追加经 `pwrite` 完成、上一代仅保留代号，省去 272 MiB 冗余 VA 映射。
pub(super) struct StoreWriter {
    directory: PathBuf,
    budget: Budget,
    meta: MetaView,
    meta_id: (u64, u64),
    mapped_gen: u64,
    current: WriteGeneration,
    previous_gen: Option<u64>,
}

impl StoreWriter {
    /// 写者在持有目录 `flock` 下打开或初始化存储，并清理遗留旧代文件。
    pub(super) fn open(directory: &Path, budget: Budget) -> io::Result<Self> {
        fs::create_dir_all(directory)?;
        let meta_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(meta_path(directory))?;
        if meta_file.metadata()?.len() < META_FILE_BYTES as u64 {
            meta_file.set_len(META_FILE_BYTES as u64)?;
        }
        let stat = meta_file.metadata()?;
        let meta_id = (stat.dev(), stat.ino());
        let meta = MetaView::map(&meta_file, true)?;
        let page = meta.page();

        let valid_meta = page.magic.load(Ordering::Acquire) == META_MAGIC;
        let prev_gen = if valid_meta {
            let current_gen = page.current_gen.load(Ordering::Acquire);
            if current_gen != 0
                && let Some(current) = WriteGeneration::open(directory, current_gen, budget)?
            {
                let candidate = current_gen.saturating_sub(1);
                let previous_gen = (candidate > 0
                    && Generation::is_valid(directory, candidate, budget)?)
                .then_some(candidate);
                let oldest = previous_gen.unwrap_or(current_gen);
                prune_stale_files(directory, oldest)?;
                return Ok(Self {
                    directory: directory.to_path_buf(),
                    budget,
                    meta,
                    meta_id,
                    mapped_gen: current_gen,
                    current,
                    previous_gen,
                });
            }
            current_gen
        } else {
            0
        };

        // 全新目录、旧格式残留或当前代打开失败：清理旧文件并单调递增代号，
        // 避免原地回退到 1 导致已映射旧第 1 代的只读进程永久失步。
        let next_gen = prev_gen
            .checked_add(1)
            .ok_or_else(|| io::Error::other("persistent cache generation overflow"))?;
        prune_stale_files(directory, u64::MAX)?;
        let current = WriteGeneration::create_fresh(directory, next_gen, budget)?;
        if valid_meta {
            page.current_gen.store(next_gen, Ordering::Release);
        } else {
            page.current_gen.store(next_gen, Ordering::Relaxed);
            page.magic.store(META_MAGIC, Ordering::Release);
        }
        Ok(Self {
            directory: directory.to_path_buf(),
            budget,
            meta,
            meta_id,
            mapped_gen: next_gen,
            current,
            previous_gen: None,
        })
    }

    #[inline]
    fn needs_remap(&self) -> bool {
        self.meta.page().current_gen.load(Ordering::Acquire) != self.mapped_gen
    }

    pub(super) fn meta_id(&self) -> (u64, u64) {
        self.meta_id
    }

    /// 写者在持有目录 `flock` 下核对目录是否被重建或轮换，必要时重映射。
    fn sync_writer(&mut self) -> io::Result<()> {
        let meta_changed = MappedStore::meta_stat(&self.directory) != Some(self.meta_id);
        if meta_changed || self.needs_remap() {
            *self = Self::open(&self.directory, self.budget)?;
        }
        Ok(())
    }

    fn rotate(&mut self) -> io::Result<()> {
        let next_gen = self
            .current
            .number()
            .checked_add(1)
            .ok_or_else(|| io::Error::other("persistent cache generation overflow"))?;
        let fresh = WriteGeneration::create_fresh(&self.directory, next_gen, self.budget)?;
        let old_previous = self.previous_gen.take();
        let demoted_gen = self.current.number();
        self.current = fresh;
        self.previous_gen = Some(demoted_gen);

        self.meta
            .page()
            .current_gen
            .store(next_gen, Ordering::Release);
        self.mapped_gen = next_gen;

        if let Some(dropped) = old_previous {
            Generation::remove(&self.directory, dropped)?;
        }
        Ok(())
    }

    /// 调用方持目录 `flock`；批量追加并仅在本代容量/条目满时轮换。
    pub(super) fn append_batch(&mut self, batch: &[(u128, u64, Vec<u8>)]) -> io::Result<()> {
        self.sync_writer()?;
        for (exact_key, fast_key, payload) in batch {
            match self
                .current
                .try_append(*exact_key, *fast_key, payload, self.budget)?
            {
                generation::AppendOutcome::Stored | generation::AppendOutcome::BucketFull => {}
                generation::AppendOutcome::GenerationFull => {
                    self.rotate()?;
                    let _ = self
                        .current
                        .try_append(*exact_key, *fast_key, payload, self.budget)?;
                }
            }
        }
        Ok(())
    }
}
