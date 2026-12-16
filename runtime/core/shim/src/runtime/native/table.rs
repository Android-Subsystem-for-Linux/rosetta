use super::lookup::LookupCache;
use crate::{source::Isa, state::JumpLayout};
use std::{
    io,
    ptr::NonNull,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

/// 每种 ISA 一张两级跳转表（布局见 [`JumpLayout`]）。生成码在动态目标的出口按
/// guest PC 内联查表并直接跳到产物入口，常数目标读代码区维护的出口槽；运行时
/// 只在 Code 锁内经代码区准入或撤销，整体回收在全部执行者排空后清空。表只保存
/// 入口地址，产物由 Code 持有到所有执行者经过静止点。
pub struct JumpTables {
    tables: [JumpTable; 2],
    /// 进程内唯一：执行线程据此判断手里的查找缓存是否属于这组表。
    id: u64,
}

/// JumpTables 的 id 来源。
static IDS: AtomicU64 = AtomicU64::new(0);

struct JumpTable {
    isa: Isa,
    root: Region,
    /// 叶的所有权；地址经根槽发布给生成码，直到全部执行者排空后的整窗释放。
    leaves: Mutex<Vec<Region>>,
}

/// 匿名私有映射上的 u64 数组。只有写入过的页占用内存，未触及的页读出 0。
pub(super) struct Region {
    address: NonNull<AtomicU64>,
    entries: usize,
}

// SAFETY: 元素只经原子操作访问，映射只在 Region 释放时解除。
unsafe impl Send for Region {}
// SAFETY: 同上；共享引用只产生 &AtomicU64。
unsafe impl Sync for Region {}

impl Region {
    pub(super) fn new(entries: usize) -> io::Result<Self> {
        Ok(Self {
            address: Self::map(entries * 8)?.cast(),
            entries,
        })
    }

    /// 起点按 `align`（2 的幂，不小于页）对齐的 Region：多映射一个 align，再解除
    /// 两端多出的部分。
    pub(super) fn aligned(entries: usize, align: usize) -> io::Result<Self> {
        let length = entries * 8;
        let address = Self::map(length + align)?;
        let start = address.addr().get();
        let head = start.next_multiple_of(align) - start;
        // SAFETY: 两段都在刚建立的映射内，之后不再访问。
        unsafe {
            if head != 0 {
                libc::munmap(address.as_ptr().cast(), head);
            }
            libc::munmap(address.as_ptr().add(head + length).cast(), align - head);
        }
        Ok(Self {
            // SAFETY: head 小于 align，仍在映射内。
            address: unsafe { address.add(head) }.cast(),
            entries,
        })
    }

    fn map(length: usize) -> io::Result<NonNull<u8>> {
        // SAFETY: 新建匿名私有映射，不覆盖任何已有地址。
        let address = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                length,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        if address == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(NonNull::new(address.cast()).expect("mmap address"))
    }

    pub(super) fn entry(&self, index: usize) -> &AtomicU64 {
        assert!(
            index < self.entries,
            "jump table index {index:#x} out of range"
        );
        // SAFETY: index 在映射内；映射与 &self 同寿。
        unsafe { &*self.address.as_ptr().add(index) }
    }

    pub(super) fn base(&self) -> u64 {
        self.address.as_ptr() as u64
    }

    /// 匿名私有页丢弃后按需重新清零。
    ///
    /// # Safety
    /// 调用方须保证无并发读者依赖本区域中原有非零条目，且清零不会破坏调用方维护的不变量。
    pub(super) unsafe fn clear(&self) -> io::Result<()> {
        // SAFETY: 范围正是本 Region 的映射；调用方已满足并发排空前提。
        if unsafe {
            libc::madvise(
                self.address.as_ptr().cast(),
                self.entries * 8,
                libc::MADV_DONTNEED,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for Region {
    fn drop(&mut self) {
        // SAFETY: 映射由本 Region 独占，此后不再访问。
        unsafe {
            libc::munmap(self.address.as_ptr().cast(), self.entries * 8);
        }
    }
}

impl JumpTables {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            tables: [JumpTable::new(Isa::A64)?, JumpTable::new(Isa::X64)?],
            id: IDS.fetch_add(1, Ordering::Relaxed) + 1,
        })
    }

    pub(in crate::runtime) fn id(&self) -> u64 {
        self.id
    }

    fn table(&self, isa: Isa) -> &JumpTable {
        &self.tables[usize::from(isa == Isa::X64)]
    }

    /// 写入 Frame.table 的根地址。
    pub(in crate::runtime) fn root(&self, isa: Isa) -> u64 {
        self.table(isa).root.base()
    }

    /// 调用方持 Code 锁；entry 的产物由 Code 持有到撤销后的静止点。
    pub(in crate::runtime) fn insert(&self, isa: Isa, pc: u64, entry: u64) -> io::Result<()> {
        let previous = self.table(isa).insert(pc, entry)?;
        if previous != 0 && previous != entry {
            LookupCache::forget(isa, pc);
        }
        Ok(())
    }

    /// 只撤下仍指向 entry 的项；同址已有新产物时保持不动。返回是否撤下。
    pub(in crate::runtime) fn remove(&self, isa: Isa, pc: u64, entry: u64) -> bool {
        let removed = self.table(isa).remove(pc, entry);
        if removed {
            LookupCache::forget(isa, pc);
        }
        removed
    }

    pub(in crate::runtime) fn get(&self, isa: Isa, pc: u64) -> u64 {
        // SAFETY: 根属于 &self 持有的表。
        unsafe { Self::lookup(self.root(isa), isa, pc) }
    }

    /// 与生成码相同的两级查表；root 为 0 或 PC 超出表的范围时返回 0。
    ///
    /// # Safety
    /// root 为 0 或某个仍存活的 JumpTables 中 isa 那张表的根。
    pub(in crate::runtime) unsafe fn lookup(root: u64, isa: Isa, pc: u64) -> u64 {
        if root == 0 || pc >> JumpLayout::GUEST_BITS != 0 {
            return 0;
        }
        // SAFETY: 根有 2^ROOT_BITS 项；非零根槽只指向该表持有的叶，叶仅在全部
        // 执行者排空后的 reset 中先清根槽再释放。
        unsafe {
            let leaf = (*(root as *const AtomicU64).add(JumpLayout::root_index(pc)))
                .load(Ordering::Acquire);
            if leaf == 0 {
                return 0;
            }
            (*(leaf as *const AtomicU64).add(JumpLayout::leaf_index(isa, pc)))
                .load(Ordering::Acquire)
        }
    }

    /// 清空全部跳转表条目与查找缓存；保留叶映射供同一地址空间继续使用。
    ///
    /// # Safety
    /// 调用方须已排空全部使用本 `JumpTables` 的执行者，且没有并发插入/查找正在读取叶表。
    pub(in crate::runtime) unsafe fn clear(&self) -> io::Result<()> {
        for table in &self.tables {
            for leaf in table
                .leaves
                .lock()
                .expect("jump table leaves poisoned")
                .iter()
            {
                // SAFETY: 沿用 `clear` 前提：全部执行者已排空。
                unsafe { leaf.clear() }?;
            }
        }
        // SAFETY: 沿用 `clear` 前提：全部执行者已排空。
        unsafe { LookupCache::clear(self.id) }
    }

    /// 地址空间整窗释放：先清查找缓存，再按表确认根槽归零后释放全部叶映射；
    /// 根映射基址与 id 保持不变，跳过对即将解除映射的叶做重复 MADV_DONTNEED。
    ///
    /// # Safety
    /// 调用方须已排空全部使用本 `JumpTables` 的执行者；叶映射释放后不得再被旧代码解引用。
    pub(in crate::runtime) unsafe fn reset(&self) -> io::Result<()> {
        // SAFETY: 沿用 `reset` 前提：全部执行者已排空。
        unsafe { LookupCache::clear(self.id) }?;
        for table in &self.tables {
            let mut leaves = table.leaves.lock().expect("jump table leaves poisoned");
            if leaves.is_empty() {
                continue;
            }
            // SAFETY: 全部执行者已排空，先将根槽清零再释放叶映射。
            unsafe { table.root.clear() }?;
            leaves.clear();
            leaves.shrink_to_fit();
        }
        Ok(())
    }

    #[cfg(test)]
    pub(in crate::runtime) fn leaf_ranges(&self, isa: Isa) -> Vec<(u64, u64)> {
        self.table(isa)
            .leaves
            .lock()
            .expect("jump table leaves poisoned")
            .iter()
            .map(|leaf| (leaf.base(), leaf.base() + (leaf.entries * 8) as u64))
            .collect()
    }
}

impl JumpTable {
    fn new(isa: Isa) -> io::Result<Self> {
        Ok(Self {
            isa,
            root: Region::new(1 << JumpLayout::ROOT_BITS)?,
            leaves: Mutex::new(Vec::new()),
        })
    }

    fn leaf(&self, pc: u64) -> Option<&AtomicU64> {
        if pc >> JumpLayout::GUEST_BITS != 0 {
            return None;
        }
        let leaf = self
            .root
            .entry(JumpLayout::root_index(pc))
            .load(Ordering::Acquire);
        if leaf == 0 {
            return None;
        }
        // SAFETY: 非零根槽只指向 leaves 持有的叶，叶仅在全部执行者排空后释放。
        Some(unsafe { &*(leaf as *const AtomicU64).add(JumpLayout::leaf_index(self.isa, pc)) })
    }

    /// 返回原表项。
    fn insert(&self, pc: u64, entry: u64) -> io::Result<u64> {
        if pc >> JumpLayout::GUEST_BITS != 0 {
            return Ok(0);
        }
        let slot = self.root.entry(JumpLayout::root_index(pc));
        if slot.load(Ordering::Acquire) == 0 {
            let mut leaves = self.leaves.lock().expect("jump table leaves poisoned");
            if slot.load(Ordering::Acquire) == 0 {
                let leaf = Region::new(1 << JumpLayout::leaf_bits(self.isa))?;
                let base = leaf.base();
                // 先将叶托管进 leaves 再以 Release 发布根槽指针，确保异常或 OOM 时绝不留悬空槽。
                leaves.push(leaf);
                slot.store(base, Ordering::Release);
            }
        }
        Ok(self
            .leaf(pc)
            .expect("published leaf")
            .swap(entry, Ordering::Release))
    }

    /// 失败只说明该项已属于另一产物或已撤下。
    fn remove(&self, pc: u64, entry: u64) -> bool {
        self.leaf(pc).is_some_and(|slot| {
            slot.compare_exchange(entry, 0, Ordering::Release, Ordering::Relaxed)
                .is_ok()
        })
    }
}
