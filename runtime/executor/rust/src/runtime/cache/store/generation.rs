//! `SHC3` 单代共享 `mmap` 存储：开放寻址哈希表、只追加数据区与无锁探测。

use super::super::mmap::{DataView, TableView};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};
use zerocopy::{
    FromBytes, Immutable, IntoBytes, KnownLayout,
    little_endian::{U32, U128},
};

pub(in crate::runtime::cache) const MAX_PACKAGE: usize = 1 << 20;
/// 包头：魔数（4B）、负载长度（4B）、精确键（16B）。
pub(in crate::runtime::cache) const HEADER_BYTES: usize = 24;
const TABLE_MAGIC: u64 = u64::from_le_bytes(*b"SHC3TABL");
const RECORD_MAGIC: u32 = u32::from_le_bytes(*b"SHC3");
const MIN_TABLE_SLOTS: usize = 64;
const MAX_PROBES: usize = 64;

#[derive(FromBytes, IntoBytes, KnownLayout, Immutable)]
#[repr(C)]
struct RecordHeader {
    magic: U32,
    len: U32,
    key: U128,
}

const _: () = assert!(std::mem::size_of::<RecordHeader>() == HEADER_BYTES);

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

    fn half_bytes(self) -> u64 {
        (self.bytes / 2).max((HEADER_BYTES + MAX_PACKAGE) as u64)
    }

    fn half_packages(self) -> usize {
        (self.packages / 2).max(1)
    }

    fn table_slots(self) -> usize {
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

/// 单次追加结果：已落盘/去重、单桶 64 探测碰撞（跳过本次缓存，不触发整代轮换）、或本代预算已满。
pub(super) enum AppendOutcome {
    Stored,
    BucketFull,
    GenerationFull,
}

pub(in crate::runtime::cache) struct Generation {
    number: u64,
    table: TableView,
    data: DataView,
    /// 仅写者保留可写数据文件 FD；读者在 `mmap` 后立即关闭 FD。
    data_file: Option<File>,
}

impl Generation {
    pub(in crate::runtime::cache) fn path(directory: &Path, number: u64, suffix: &str) -> PathBuf {
        directory.join(format!("{number:016}.{suffix}"))
    }

    pub(super) fn number(&self) -> u64 {
        self.number
    }

    pub(super) fn into_readonly(mut self) -> Self {
        self.data_file = None;
        self
    }

    pub(super) fn create_fresh(directory: &Path, number: u64, budget: Budget) -> io::Result<Self> {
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

    pub(super) fn open(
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

    pub(super) fn remove(directory: &Path, number: u64) -> io::Result<()> {
        for suffix in ["table", "data", "index"] {
            match fs::remove_file(Self::path(directory, number, suffix)) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        Ok(())
    }

    pub(super) fn count(&self) -> usize {
        self.table.header().count.load(Ordering::Acquire) as usize
    }

    fn data_tail(&self) -> u64 {
        self.table.header().data_tail.load(Ordering::Acquire)
    }

    fn read_record(&self, loc: u64) -> Option<(u128, &[u8])> {
        let (offset, len) = unpack_loc(loc);
        if len > MAX_PACKAGE {
            return None;
        }
        let tail = self.table.header().data_tail.load(Ordering::Acquire);
        let record = self.data.slice(offset, HEADER_BYTES + len, tail)?;
        let (header, payload) = RecordHeader::ref_from_prefix(record).ok()?;
        (header.magic.get() == RECORD_MAGIC && header.len.get() as usize == len)
            .then_some((header.key.get(), payload))
    }

    pub(super) fn find_exact(&self, exact_key: u128, fast_key: u64) -> Option<&[u8]> {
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
                let (stored_key, payload) = self.read_record(loc)?;
                return (stored_key == exact_key).then_some(payload);
            }
        }
        None
    }

    pub(super) fn for_each_fast<'a>(
        &'a self,
        fast_key: u64,
        visit: &mut impl FnMut(u128, &'a [u8]),
    ) {
        let slots = self.table.slots();
        let mask = slots.len() - 1;
        let start = fast_key as usize;
        for step in 0..MAX_PROBES.min(slots.len()) {
            let slot = &slots[(start.wrapping_add(step)) & mask];
            let lo = slot.key_lo.load(Ordering::Acquire);
            if lo == 0 {
                return;
            }
            if slot.fast_key.load(Ordering::Relaxed) != fast_key {
                continue;
            }
            let hi = slot.key_hi.load(Ordering::Relaxed);
            let loc = slot.loc.load(Ordering::Relaxed);
            let Some((stored_key, payload)) = self.read_record(loc) else {
                continue;
            };
            if nonzero_lo(stored_key) != lo || (stored_key >> 64) as u64 != hi {
                continue;
            }
            visit(stored_key, payload);
        }
    }

    /// 查找空闲槽位；表探测满时返回 `None`；已存在相同精确键返回 `Some(None)`。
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

    /// 调用方持目录 `flock`；仅在本代容量/条目预算已满时返回 `GenerationFull` 触发轮换。
    pub(super) fn try_append(
        &mut self,
        exact_key: u128,
        fast_key: u64,
        payload: &[u8],
        budget: Budget,
    ) -> io::Result<AppendOutcome> {
        let len =
            u32::try_from(payload.len()).map_err(|_| io::Error::other("package too large"))?;
        let Some(slot_choice) = self.find_free_slot(exact_key, fast_key) else {
            return Ok(if self.count() >= budget.half_packages() {
                AppendOutcome::GenerationFull
            } else {
                AppendOutcome::BucketFull
            });
        };
        let Some(slot_index) = slot_choice else {
            // 当前代已存在相同精确键，跳过重复写入。
            return Ok(AppendOutcome::Stored);
        };
        let offset = self.data_tail().next_multiple_of(8);
        let new_tail = offset
            .checked_add((HEADER_BYTES + payload.len()) as u64)
            .ok_or_else(|| io::Error::other("data offset overflow"))?;
        if new_tail > budget.half_bytes()
            || new_tail > self.data.capacity() as u64
            || self.count() >= budget.half_packages()
        {
            return Ok(AppendOutcome::GenerationFull);
        }
        let Some(loc) = pack_loc(offset, len) else {
            return Ok(AppendOutcome::GenerationFull);
        };

        let file = self
            .data_file
            .as_ref()
            .ok_or_else(|| io::Error::other("read-only generation cannot append"))?;
        let header = RecordHeader {
            magic: U32::new(RECORD_MAGIC),
            len: U32::new(len),
            key: U128::new(exact_key),
        };
        let mut record = Vec::with_capacity(HEADER_BYTES + payload.len());
        record.extend_from_slice(header.as_bytes());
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
        Ok(AppendOutcome::Stored)
    }
}
