//! 已发布产物登记表及 4 KiB 代码页 rank 目录。
use super::super::{Executable, mmap::Mapping};
use rustix::mm::ProtFlags;
use std::{
    io,
    sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering},
};

/// 逻辑页与槽几何：每 4 KiB 逻辑页含 64 个 64 B 对齐槽，与宿主页大小解耦。
const PAGE_SHIFT: usize = 12;
const PAGE_BYTES: usize = 1 << PAGE_SHIFT;
const SLOT_SHIFT: usize = 6;

const _: () = assert!(1 << SLOT_SHIFT == super::Arena::ALIGN);
const _: () = assert!(size_of::<PageRank>() == 16);

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Owner {
    pub(super) start: usize,
    pub(super) executable: *const Executable,
}

/// 每个 4 KiB 逻辑代码页的 rank 记录：
/// `before_plus_one` 为严格早于本页起点的产物数 + 1（0 表示尚未使用），
/// `starts` 的 bit k 标记本页第 k 个 64 B 槽是否为产物起点。
#[repr(C)]
struct PageRank {
    before_plus_one: AtomicU32,
    starts: AtomicU64,
}

/// 已发布产物按起点升序的登记表：执行重入、信号处理与原子续点按宿主 PC 偏移
/// O(1) 查回所在产物。只由 Arena 在 `&mut` 下追加，先写项与目录再以 Release
/// 发布长度；整体回收在排空全部执行者后截断并重建保留前缀。
pub(super) struct Owners {
    entries: Mapping,
    capacity: usize,
    len: AtomicUsize,
    directory: Mapping,
    pages: usize,
}

impl Owners {
    pub(super) fn new(budget: usize, page_size: usize) -> io::Result<Self> {
        let capacity = budget / super::Arena::ALIGN;
        let pages = budget.div_ceil(PAGE_BYTES);
        if u32::try_from(capacity + 1).is_err() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "code arena budget exceeds owner index range",
            ));
        }
        let entries_bytes = (capacity * size_of::<Owner>()).next_multiple_of(page_size);
        let directory_bytes = (pages * size_of::<PageRank>()).next_multiple_of(page_size);
        let rw = ProtFlags::READ | ProtFlags::WRITE;
        let entries = Mapping::anonymous(entries_bytes, rw)?;
        let directory = Mapping::anonymous(directory_bytes, rw)?;
        Ok(Self {
            entries,
            capacity,
            len: AtomicUsize::new(0),
            directory,
            pages,
        })
    }

    fn entries_ptr(&self) -> *mut Owner {
        self.entries.as_ptr().cast::<Owner>()
    }

    fn directory_ptr(&self) -> *mut PageRank {
        self.directory.as_ptr().cast::<PageRank>()
    }

    pub(super) fn full(&self) -> bool {
        self.len.load(Ordering::Relaxed) == self.capacity
    }

    /// # Safety
    /// 唯一写者，`start` 与 `consumed` 按 `Arena::ALIGN` 对齐，`consumed > 0`，
    /// `start` 严格大于全部已登记起点，且范围在 Arena 预算内、表未满。
    pub(super) unsafe fn push(&self, start: usize, consumed: usize, executable: *const Executable) {
        let len = self.len.load(Ordering::Relaxed);
        assert!(len < self.capacity, "owner table full");
        // SAFETY: len 之后的项尚未发布，读者看不到这次写入。
        unsafe {
            self.entries_ptr()
                .add(len)
                .write(Owner { start, executable });
        }
        self.record_page_span(len, start, consumed);
        self.len.store(len + 1, Ordering::Release);
    }

    fn record_page_span(&self, index: usize, start: usize, consumed: usize) {
        assert!(
            consumed > 0
                && start.is_multiple_of(1 << SLOT_SHIFT)
                && consumed.is_multiple_of(1 << SLOT_SHIFT),
            "unaligned or empty owner span: start={start:#x} consumed={consumed:#x}"
        );
        let first_page = start >> PAGE_SHIFT;
        let last_page = (start + consumed - 1) >> PAGE_SHIFT;
        assert!(last_page < self.pages, "owner span exceeds page directory");
        let slot = (start >> SLOT_SHIFT) & 63;
        let directory = self.directory_ptr();
        // SAFETY: 唯一写者（或已排空执行者的 truncate），页号均在 directory 映射内。
        unsafe {
            let first = &*directory.add(first_page);
            if first.before_plus_one.load(Ordering::Relaxed) == 0 {
                first
                    .before_plus_one
                    .store((index + 1) as u32, Ordering::Relaxed);
            }
            let starts = first.starts.load(Ordering::Relaxed);
            first
                .starts
                .store(starts | (1u64 << slot), Ordering::Relaxed);
            for page in (first_page + 1)..=last_page {
                let entry = &*directory.add(page);
                entry
                    .before_plus_one
                    .store((index + 2) as u32, Ordering::Relaxed);
                entry.starts.store(0, Ordering::Relaxed);
            }
        }
    }

    fn published(&self) -> &[Owner] {
        let len = self.len.load(Ordering::Acquire);
        // SAFETY: 前 len 项已完整写入并经 Release 发布。
        unsafe { std::slice::from_raw_parts(self.entries_ptr(), len) }
    }

    pub(super) fn find(&self, offset: usize) -> Option<Owner> {
        let owners = self.published();
        let page = offset >> PAGE_SHIFT;
        if page >= self.pages {
            return None;
        }
        // SAFETY: page < self.pages，且上面的 Acquire 已与对应发布配对；同页后续追加的
        // 起点位严格大于已发布产物的 slot，被 prefix 掩码隔离。
        let entry = unsafe { &*self.directory_ptr().add(page) };
        let before_plus_one = entry.before_plus_one.load(Ordering::Relaxed);
        if before_plus_one == 0 {
            return None;
        }
        let starts = entry.starts.load(Ordering::Relaxed);
        let slot = (offset >> SLOT_SHIFT) & 63;
        let prefix = u64::MAX >> (63 - slot);
        let count = (before_plus_one as usize - 1) + (starts & prefix).count_ones() as usize;
        let index = count.checked_sub(1)?;
        owners.get(index).copied()
    }

    /// 截断 `mark` 之后的产物登记并重建保留前缀的页目录。
    ///
    /// # Safety
    /// 调用方须已排空全部可能调用 `find` 的并发执行者与信号处理路径，且起点不小于
    /// `mark` 的产物均已撤销。
    pub(super) unsafe fn truncate(&self, mark: usize, page_size: usize) -> io::Result<()> {
        let keep = self.published().partition_point(|owner| owner.start < mark);
        self.len.store(keep, Ordering::Release);
        let used_entries = (keep * size_of::<Owner>()).next_multiple_of(page_size);
        if used_entries < self.entries.len() {
            // SAFETY: 调用方已排空全部读者，尾部按宿主页对齐。
            unsafe {
                self.entries
                    .dontneed(used_entries, self.entries.len() - used_entries)?;
            }
        }
        let keep_pages = if keep == 0 {
            0
        } else {
            mark.div_ceil(PAGE_BYTES)
        };
        let used_dir_bytes = (keep_pages * size_of::<PageRank>()).next_multiple_of(page_size);
        if used_dir_bytes < self.directory.len() {
            // SAFETY: 调用方已排空全部读者，尾部按宿主页对齐。
            unsafe {
                self.directory
                    .dontneed(used_dir_bytes, self.directory.len() - used_dir_bytes)?;
            }
        }
        // MADV_DONTNEED 只清零 used_dir_bytes 之后的整页，保留页内剩余目录项须显式清零。
        let clear_entries = (used_dir_bytes / size_of::<PageRank>()).min(self.pages);
        // SAFETY: 调用方已排空全部执行者，clear_entries <= self.pages。
        unsafe {
            std::ptr::write_bytes(self.directory_ptr(), 0, clear_entries);
        }
        let kept = self.published();
        for (index, owner) in kept.iter().enumerate() {
            let end = kept.get(index + 1).map_or(mark, |next| next.start);
            self.record_page_span(index, owner.start, end - owner.start);
        }
        Ok(())
    }
}
