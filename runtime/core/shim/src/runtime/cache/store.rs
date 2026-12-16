//! `SHC3` 两代共享 `mmap` 追加存储：固定大小开放寻址哈希表、零拷贝数据映射与无锁读者热路径。
//!
//! 每组编译条件目录包含：
//! - `lock`：写者排他 `flock` 文件；
//! - `meta`：4 KiB 共享页，记录 `epoch`、`current_gen` 与 `previous_gen`；
//! - `<gen>.table`：64 B 代头（含每代单调只增的 `data_tail`、`count`、`slot_mask`）+ 定长 32 B
//!   开放寻址槽数组，跨进程共享同一份内核页缓存；
//! - `<gen>.data`：严格只追加数据文件，只读映射至半代容量上限，读路径按 `data_tail` 零拷贝切片。
#![forbid(unsafe_code)]

use super::mmap::{DataView, META_FILE_BYTES, MetaView, TableView};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::{FileExt, MetadataExt},
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

pub(super) const MAX_PACKAGE: usize = 1 << 20;
/// 包头：魔数（4B）、负载长度（4B）、精确键（16B）。
pub(super) const HEADER_BYTES: usize = 24;
const META_MAGIC: u64 = u64::from_le_bytes(*b"SHC3META");
const TABLE_MAGIC: u64 = u64::from_le_bytes(*b"SHC3TABL");
const RECORD_MAGIC: u32 = u32::from_le_bytes(*b"SHC3");
const MIN_TABLE_SLOTS: usize = 64;
const MAX_PROBES: usize = 64;

/// 两代合计的上限；每代各占一半。
#[derive(Clone, Copy, Debug)]
pub(in crate::runtime) struct Budget {
    pub bytes: u64,
    pub packages: usize,
}

impl Budget {
    pub(in crate::runtime) const DEFAULT: Self = Self {
        bytes: 256 << 20,
        packages: 1 << 19,
    };

    pub(super) fn half_bytes(self) -> u64 {
        (self.bytes / 2).max((HEADER_BYTES + MAX_PACKAGE) as u64)
    }

    pub(super) fn half_packages(self) -> usize {
        (self.packages / 2).max(1)
    }

    pub(super) fn table_slots(self) -> usize {
        self.half_packages()
            .saturating_mul(2)
            .next_power_of_two()
            .max(MIN_TABLE_SLOTS)
    }
}

#[inline]
fn nonzero_lo(exact_key: u128) -> u64 {
    let lo = exact_key as u64;
    if lo == 0 { 1 } else { lo }
}

#[inline]
fn pack_loc(offset: u64, payload_len: u32) -> Option<u64> {
    let offset_div8 = u32::try_from(offset / 8).ok()?;
    Some(u64::from(offset_div8) | (u64::from(payload_len) << 32))
}

#[inline]
fn unpack_loc(loc: u64) -> (usize, usize) {
    let offset = ((loc & 0xffff_ffff) as usize).saturating_mul(8);
    let len = (loc >> 32) as usize;
    (offset, len)
}

pub(super) struct Generation {
    number: u64,
    table: TableView,
    data: DataView,
    /// 仅写者保留可写数据文件 FD；读者在 `mmap` 后立即关闭 FD。
    data_file: Option<File>,
}

impl Generation {
    pub(super) fn path(directory: &Path, number: u64, suffix: &str) -> PathBuf {
        directory.join(format!("{number:016}.{suffix}"))
    }

    fn create_fresh(directory: &Path, number: u64, budget: Budget) -> io::Result<Self> {
        let slots = budget.table_slots();
        let table_bytes = TableView::required_bytes(slots)?;
        let table_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(Self::path(directory, number, "table"))?;
        table_file.set_len(table_bytes as u64)?;
        let data_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(Self::path(directory, number, "data"))?;

        let table = TableView::map(&table_file, slots, true)?;
        let header = table.header();
        header.data_tail.store(0, Ordering::Relaxed);
        header.count.store(0, Ordering::Relaxed);
        header
            .slot_mask
            .store((slots - 1) as u64, Ordering::Relaxed);
        header.magic.store(TABLE_MAGIC, Ordering::Release);

        let capacity = usize::try_from(budget.half_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "data capacity overflow"))?;
        let data = DataView::map_readonly(&data_file, capacity)?;
        Ok(Self {
            number,
            table,
            data,
            data_file: Some(data_file),
        })
    }

    fn open(
        directory: &Path,
        number: u64,
        budget: Budget,
        writable: bool,
    ) -> io::Result<Option<Self>> {
        let table_path = Self::path(directory, number, "table");
        let data_path = Self::path(directory, number, "data");
        let table_file = match OpenOptions::new()
            .read(true)
            .write(writable)
            .open(&table_path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let data_file = match OpenOptions::new()
            .read(true)
            .write(writable)
            .open(&data_path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let slots = budget.table_slots();
        let Ok(table) = TableView::map(&table_file, slots, writable) else {
            return Ok(None);
        };
        let header = table.header();
        if header.magic.load(Ordering::Acquire) != TABLE_MAGIC
            || header.slot_mask.load(Ordering::Relaxed) != (slots - 1) as u64
        {
            return Ok(None);
        }
        let file_len = data_file.metadata()?.len();
        let published_tail = header.data_tail.load(Ordering::Acquire);
        if published_tail > file_len {
            // 数据文件被外部截断时拒绝映射，防止 SIGBUS。
            return Ok(None);
        }
        let capacity = usize::try_from(budget.half_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "data capacity overflow"))?;
        let data = DataView::map_readonly(&data_file, capacity)?;
        Ok(Some(Self {
            number,
            table,
            data,
            data_file: writable.then_some(data_file),
        }))
    }

    fn remove(directory: &Path, number: u64) -> io::Result<()> {
        for suffix in ["table", "data", "index"] {
            match fs::remove_file(Self::path(directory, number, suffix)) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        Ok(())
    }

    fn count(&self) -> usize {
        self.table.header().count.load(Ordering::Acquire) as usize
    }

    fn data_tail(&self) -> u64 {
        self.table.header().data_tail.load(Ordering::Acquire)
    }

    fn read_record(&self, expected_key: u128, loc: u64) -> Option<&[u8]> {
        let (offset, len) = unpack_loc(loc);
        if len > MAX_PACKAGE {
            return None;
        }
        let tail = self.table.header().data_tail.load(Ordering::Acquire);
        let record = self.data.slice(offset, HEADER_BYTES + len, tail)?;
        let (header, payload) = record.split_at(HEADER_BYTES);
        let magic = u32::from_le_bytes(header[0..4].try_into().expect("magic field"));
        let stored_len = u32::from_le_bytes(header[4..8].try_into().expect("length field"));
        let stored_key = u128::from_le_bytes(header[8..24].try_into().expect("key field"));
        (magic == RECORD_MAGIC && stored_len as usize == len && stored_key == expected_key)
            .then_some(payload)
    }

    fn read_record_unchecked_key(&self, loc: u64) -> Option<(u128, &[u8])> {
        let (offset, len) = unpack_loc(loc);
        if len > MAX_PACKAGE {
            return None;
        }
        let tail = self.table.header().data_tail.load(Ordering::Acquire);
        let record = self.data.slice(offset, HEADER_BYTES + len, tail)?;
        let (header, payload) = record.split_at(HEADER_BYTES);
        let magic = u32::from_le_bytes(header[0..4].try_into().expect("magic field"));
        let stored_len = u32::from_le_bytes(header[4..8].try_into().expect("length field"));
        let stored_key = u128::from_le_bytes(header[8..24].try_into().expect("key field"));
        (magic == RECORD_MAGIC && stored_len as usize == len).then_some((stored_key, payload))
    }

    fn find_exact(&self, exact_key: u128, fast_key: u64) -> Option<&[u8]> {
        let slots = self.table.slots();
        let mask = slots.len() - 1;
        let want_lo = nonzero_lo(exact_key);
        let want_hi = (exact_key >> 64) as u64;
        let start = fast_key as usize;
        for step in 0..MAX_PROBES.min(slots.len()) {
            let slot = &slots[(start.wrapping_add(step)) & mask];
            let lo = slot.key_lo.load(Ordering::Acquire);
            if lo == 0 {
                return None;
            }
            if lo == want_lo && slot.key_hi.load(Ordering::Relaxed) == want_hi {
                let loc = slot.loc.load(Ordering::Relaxed);
                return self.read_record(exact_key, loc);
            }
        }
        None
    }

    fn probe_fast<'a, T>(
        &'a self,
        fast_key: u64,
        accept: &mut impl FnMut(u128, &'a [u8]) -> Option<T>,
    ) -> Option<(T, u128, &'a [u8])> {
        let slots = self.table.slots();
        let mask = slots.len() - 1;
        let start = fast_key as usize;
        for step in 0..MAX_PROBES.min(slots.len()) {
            let slot = &slots[(start.wrapping_add(step)) & mask];
            let lo = slot.key_lo.load(Ordering::Acquire);
            if lo == 0 {
                return None;
            }
            if slot.fast_key.load(Ordering::Relaxed) != fast_key {
                continue;
            }
            let hi = slot.key_hi.load(Ordering::Relaxed);
            let loc = slot.loc.load(Ordering::Relaxed);
            let Some((stored_key, payload)) = self.read_record_unchecked_key(loc) else {
                continue;
            };
            if nonzero_lo(stored_key) != lo || (stored_key >> 64) as u64 != hi {
                continue;
            }
            if let Some(value) = accept(stored_key, payload) {
                return Some((value, stored_key, payload));
            }
        }
        None
    }

    fn contains_exact(&self, exact_key: u128, fast_key: u64) -> bool {
        let slots = self.table.slots();
        let mask = slots.len() - 1;
        let want_lo = nonzero_lo(exact_key);
        let want_hi = (exact_key >> 64) as u64;
        let start = fast_key as usize;
        for step in 0..MAX_PROBES.min(slots.len()) {
            let slot = &slots[(start.wrapping_add(step)) & mask];
            let lo = slot.key_lo.load(Ordering::Acquire);
            if lo == 0 {
                return false;
            }
            if lo == want_lo && slot.key_hi.load(Ordering::Relaxed) == want_hi {
                return true;
            }
        }
        false
    }

    /// 查找空闲槽位；表探测满时返回 `None`，触发代际轮换。
    fn find_free_slot(&self, exact_key: u128, fast_key: u64) -> Option<Option<usize>> {
        let slots = self.table.slots();
        let mask = slots.len() - 1;
        let want_lo = nonzero_lo(exact_key);
        let want_hi = (exact_key >> 64) as u64;
        let start = fast_key as usize;
        for step in 0..MAX_PROBES.min(slots.len()) {
            let index = (start.wrapping_add(step)) & mask;
            let slot = &slots[index];
            let lo = slot.key_lo.load(Ordering::Acquire);
            if lo == 0 {
                return Some(Some(index));
            }
            if lo == want_lo && slot.key_hi.load(Ordering::Relaxed) == want_hi {
                return Some(None);
            }
        }
        None
    }

    /// 调用方持目录 `flock`；返回 `Ok(false)` 表示需要轮换到新一代再写。
    fn try_append(
        &mut self,
        exact_key: u128,
        fast_key: u64,
        payload: &[u8],
        budget: Budget,
    ) -> io::Result<bool> {
        let len =
            u32::try_from(payload.len()).map_err(|_| io::Error::other("package too large"))?;
        let Some(slot_choice) = self.find_free_slot(exact_key, fast_key) else {
            return Ok(false);
        };
        let Some(slot_index) = slot_choice else {
            // 当前代已存在相同精确键，跳过重复写入。
            return Ok(true);
        };
        let offset = self.data_tail().next_multiple_of(8);
        let new_tail = offset
            .checked_add((HEADER_BYTES + payload.len()) as u64)
            .ok_or_else(|| io::Error::other("data offset overflow"))?;
        if new_tail > budget.half_bytes()
            || new_tail > self.data.capacity() as u64
            || self.count() >= budget.half_packages()
        {
            return Ok(false);
        }
        let Some(loc) = pack_loc(offset, len) else {
            return Ok(false);
        };

        let file = self
            .data_file
            .as_ref()
            .ok_or_else(|| io::Error::other("read-only generation cannot append"))?;
        let mut record = Vec::with_capacity(HEADER_BYTES + payload.len());
        record.extend_from_slice(&RECORD_MAGIC.to_le_bytes());
        record.extend_from_slice(&len.to_le_bytes());
        record.extend_from_slice(&exact_key.to_le_bytes());
        record.extend_from_slice(payload);
        file.write_all_at(&record, offset)?;

        // 先发布 data_tail，再发布槽位非原子字段，最后以 key_lo Release 公开给无锁读者。
        let header = self.table.header();
        header.data_tail.store(new_tail, Ordering::Release);
        let slot = &self.table.slots()[slot_index];
        slot.key_hi
            .store((exact_key >> 64) as u64, Ordering::Relaxed);
        slot.fast_key.store(fast_key, Ordering::Relaxed);
        slot.loc.store(loc, Ordering::Relaxed);
        slot.key_lo.store(nonzero_lo(exact_key), Ordering::Release);
        header.count.fetch_add(1, Ordering::Release);
        Ok(true)
    }
}

/// 一组编译条件的跨进程共享 `mmap` 存储（当前代 + 可选上一代）。
pub(super) struct MappedStore {
    directory: PathBuf,
    budget: Budget,
    writable: bool,
    meta: MetaView,
    meta_id: (u64, u64),
    mapped_epoch: u64,
    current: Generation,
    previous: Option<Generation>,
}

impl MappedStore {
    fn meta_path(directory: &Path) -> PathBuf {
        directory.join("meta")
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
        let meta_file = match File::open(Self::meta_path(directory)) {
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
        // 重试几次应对恰好并发的代际轮换。
        for _ in 0..4 {
            let epoch = page.epoch.load(Ordering::Acquire);
            let current_gen = page.current_gen.load(Ordering::Acquire);
            let previous_gen = page.previous_gen.load(Ordering::Acquire);
            if current_gen == 0 {
                return Ok(None);
            }
            let Some(current) = Generation::open(directory, current_gen, budget, false)? else {
                continue;
            };
            let previous = if previous_gen != 0 {
                Generation::open(directory, previous_gen, budget, false)?
            } else {
                None
            };
            if page.epoch.load(Ordering::Acquire) == epoch {
                return Ok(Some(Self {
                    directory: directory.to_path_buf(),
                    budget,
                    writable: false,
                    meta,
                    meta_id,
                    mapped_epoch: epoch,
                    current,
                    previous,
                }));
            }
        }
        Ok(None)
    }

    /// 写者在持有目录 `flock` 下打开或初始化存储，并清理遗留旧代文件。
    pub(super) fn open_writable(directory: &Path, budget: Budget) -> io::Result<Self> {
        fs::create_dir_all(directory)?;
        let meta_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(Self::meta_path(directory))?;
        if meta_file.metadata()?.len() < META_FILE_BYTES as u64 {
            meta_file.set_len(META_FILE_BYTES as u64)?;
        }
        let stat = meta_file.metadata()?;
        let meta_id = (stat.dev(), stat.ino());
        let meta = MetaView::map(&meta_file, true)?;
        let page = meta.page();

        if page.magic.load(Ordering::Acquire) == META_MAGIC {
            let epoch = page.epoch.load(Ordering::Acquire);
            let current_gen = page.current_gen.load(Ordering::Acquire);
            let previous_gen = page.previous_gen.load(Ordering::Acquire);
            if current_gen != 0
                && let Some(current) = Generation::open(directory, current_gen, budget, true)?
            {
                let previous = if previous_gen != 0 {
                    Generation::open(directory, previous_gen, budget, false)?
                } else {
                    None
                };
                let oldest = previous.as_ref().map_or(current_gen, |prev| prev.number);
                Self::prune_stale_files(directory, oldest)?;
                return Ok(Self {
                    directory: directory.to_path_buf(),
                    budget,
                    writable: true,
                    meta,
                    meta_id,
                    mapped_epoch: epoch,
                    current,
                    previous,
                });
            }
        }

        // 全新目录、旧格式（如 SHC2）残留或崩溃半初始化：从第 1 代重建并清理所有旧文件。
        Self::prune_stale_files(directory, u64::MAX)?;
        let current = Generation::create_fresh(directory, 1, budget)?;
        page.current_gen.store(1, Ordering::Relaxed);
        page.previous_gen.store(0, Ordering::Relaxed);
        page.epoch.store(1, Ordering::Relaxed);
        page.magic.store(META_MAGIC, Ordering::Release);
        Ok(Self {
            directory: directory.to_path_buf(),
            budget,
            writable: true,
            meta,
            meta_id,
            mapped_epoch: 1,
            current,
            previous: None,
        })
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

    /// 零 syscall 检测其他进程是否已完成代际轮换。
    #[inline]
    pub(super) fn needs_remap(&self) -> bool {
        self.meta.page().epoch.load(Ordering::Acquire) != self.mapped_epoch
    }

    pub(super) fn meta_id(&self) -> (u64, u64) {
        self.meta_id
    }

    /// 在短写锁下追平最新代际映射；不改变读写角色。
    pub(super) fn remap(&mut self) -> io::Result<()> {
        if !self.needs_remap() {
            return Ok(());
        }
        if self.writable {
            *self = Self::open_writable(&self.directory, self.budget)?;
        } else if let Some(fresh) = Self::open_readonly(&self.directory, self.budget)? {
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

    /// 无锁预扫描快速查表：对命中同一 `fast_key` 的候选记录调用 `accept(exact_key, payload)`。
    pub(super) fn probe_fast<'a, T>(
        &'a self,
        fast_key: u64,
        mut accept: impl FnMut(u128, &'a [u8]) -> Option<T>,
    ) -> Option<(T, u128, &'a [u8], bool)> {
        if let Some((value, key, payload)) = self.current.probe_fast(fast_key, &mut accept) {
            return Some((value, key, payload, false));
        }
        self.previous
            .as_ref()
            .and_then(|prev| prev.probe_fast(fast_key, &mut accept))
            .map(|(value, key, payload)| (value, key, payload, true))
    }

    /// 写者在持有目录 `flock` 下核对目录是否被重建或轮换，必要时重映射。
    fn sync_writer(&mut self) -> io::Result<()> {
        let meta_changed = match fs::metadata(Self::meta_path(&self.directory)) {
            Ok(stat) => (stat.dev(), stat.ino()) != self.meta_id,
            Err(_) => true,
        };
        if !self.writable || meta_changed || self.needs_remap() {
            *self = Self::open_writable(&self.directory, self.budget)?;
        }
        Ok(())
    }

    fn rotate(&mut self) -> io::Result<()> {
        let next_gen = self.current.number + 1;
        let fresh = Generation::create_fresh(&self.directory, next_gen, self.budget)?;
        let old_previous = self.previous.take();
        let prev_gen_num = self.current.number;

        // 切换为只读句柄（不再向旧代追加），复用已有映射或按只读方式接管。
        let mut demoted = std::mem::replace(&mut self.current, fresh);
        demoted.data_file = None;
        self.previous = Some(demoted);

        let page = self.meta.page();
        page.previous_gen.store(prev_gen_num, Ordering::Relaxed);
        page.current_gen.store(next_gen, Ordering::Relaxed);
        let new_epoch = page.epoch.fetch_add(1, Ordering::Release) + 1;
        self.mapped_epoch = new_epoch;

        if let Some(dropped) = old_previous {
            Generation::remove(&self.directory, dropped.number)?;
        }
        Ok(())
    }

    /// 调用方持目录 `flock`；批量追加并按需轮换。
    pub(super) fn append_batch(&mut self, batch: &[(u128, u64, Vec<u8>)]) -> io::Result<()> {
        self.sync_writer()?;
        for (exact_key, fast_key, payload) in batch {
            if self.current.contains_exact(*exact_key, *fast_key) {
                continue;
            }
            if !self
                .current
                .try_append(*exact_key, *fast_key, payload, self.budget)?
            {
                self.rotate()?;
                let _ = self
                    .current
                    .try_append(*exact_key, *fast_key, payload, self.budget)?;
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.current.count() + self.previous.as_ref().map_or(0, Generation::count)
    }
}
