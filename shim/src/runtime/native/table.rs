use crate::{source::Isa, state::JumpLayout};
use std::{
    io,
    ptr::NonNull,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

/// 每种 ISA 一张两级跳转表（布局见 [`JumpLayout`]）。生成码在每个出口按
/// guest PC 内联查表并直接跳到产物入口，常数目标则直接读发布时填入的叶槽
/// 地址（见 [`Self::slot`]）；运行时只在 Code 锁内准入或撤销，整体回收在全部
/// 执行者排空后清空。表只保存入口地址，产物由 Code 持有到所有执行者经过
/// 静止点。
pub struct JumpTables {
    tables: [JumpTable; 2],
}

struct JumpTable {
    isa: Isa,
    root: Region,
    /// 叶的所有权；地址经根槽发布给生成码，表存活期间不释放。
    leaves: Mutex<Vec<Region>>,
}

/// 匿名私有映射上的 u64 数组。只有写入过的页占用内存，未触及的页读出 0。
struct Region {
    address: NonNull<AtomicU64>,
    entries: usize,
}

// SAFETY: 元素只经原子操作访问，映射只在 Region 释放时解除。
unsafe impl Send for Region {}
// SAFETY: 同上；共享引用只产生 &AtomicU64。
unsafe impl Sync for Region {}

impl Region {
    fn new(entries: usize) -> io::Result<Self> {
        // SAFETY: 新建匿名私有映射，不覆盖任何已有地址。
        let address = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                entries * 8,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        if address == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            address: NonNull::new(address.cast()).expect("mmap address"),
            entries,
        })
    }

    fn entry(&self, index: usize) -> &AtomicU64 {
        assert!(
            index < self.entries,
            "jump table index {index:#x} out of range"
        );
        // SAFETY: index 在映射内；映射与 &self 同寿。
        unsafe { &*self.address.as_ptr().add(index) }
    }

    fn base(&self) -> u64 {
        self.address.as_ptr() as u64
    }

    /// 匿名私有页丢弃后按需重新清零。
    fn clear(&self) -> io::Result<()> {
        // SAFETY: 范围正是本 Region 的映射；调用方已排空全部读者。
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

/// 不在任何表中的常数目标读到的槽：恒为 0，查表总是未命中。
static UNLINKED: AtomicU64 = AtomicU64::new(0);

impl JumpTables {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            tables: [JumpTable::new(Isa::A64)?, JumpTable::new(Isa::X64)?],
        })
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
        self.table(isa).insert(pc, entry)
    }

    /// 常数目标 pc 的叶槽地址，叶不存在时先分配；叶与表同寿，整体回收只清零。
    /// pc 超出表的范围时返回恒为 0 的槽。调用方持 Code 锁。
    pub(in crate::runtime) fn slot(&self, isa: Isa, pc: u64) -> io::Result<u64> {
        Ok(self
            .table(isa)
            .published(pc)?
            .map_or_else(Self::unlinked, |slot| slot.as_ptr() as u64))
    }

    /// 未接入跳转表的代码区为常数出口填入的槽。
    pub(in crate::runtime) fn unlinked() -> u64 {
        UNLINKED.as_ptr() as u64
    }

    /// 只撤下仍指向 entry 的项；同址已有新产物时保持不动。
    pub(in crate::runtime) fn remove(&self, isa: Isa, pc: u64, entry: u64) {
        self.table(isa).remove(pc, entry);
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
        // SAFETY: 根有 2^ROOT_BITS 项；非零根槽只指向该表持有、与表同寿的叶。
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

    /// 调用方已排空全部执行者。
    pub(in crate::runtime) fn clear(&self) -> io::Result<()> {
        for table in &self.tables {
            for leaf in table
                .leaves
                .lock()
                .expect("jump table leaves poisoned")
                .iter()
            {
                leaf.clear()?;
            }
        }
        Ok(())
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
        // SAFETY: 非零根槽只指向 leaves 持有的叶，叶与表同寿。
        Some(unsafe { &*(leaf as *const AtomicU64).add(JumpLayout::leaf_index(self.isa, pc)) })
    }

    /// pc 的叶槽，叶不存在时先分配；pc 超出表的范围时为 None。
    fn published(&self, pc: u64) -> io::Result<Option<&AtomicU64>> {
        if pc >> JumpLayout::GUEST_BITS != 0 {
            return Ok(None);
        }
        let slot = self.root.entry(JumpLayout::root_index(pc));
        if slot.load(Ordering::Acquire) == 0 {
            let leaf = Region::new(1 << JumpLayout::leaf_bits(self.isa))?;
            // 新叶全为 0；Release 让生成码经地址依赖看到完整的叶。
            slot.store(leaf.base(), Ordering::Release);
            self.leaves
                .lock()
                .expect("jump table leaves poisoned")
                .push(leaf);
        }
        Ok(self.leaf(pc))
    }

    fn insert(&self, pc: u64, entry: u64) -> io::Result<()> {
        if let Some(slot) = self.published(pc)? {
            slot.store(entry, Ordering::Release);
        }
        Ok(())
    }

    fn remove(&self, pc: u64, entry: u64) {
        if let Some(slot) = self.leaf(pc) {
            // 失败只说明该项已属于另一产物或已撤下。
            let _ = slot.compare_exchange(entry, 0, Ordering::Release, Ordering::Relaxed);
        }
    }
}
