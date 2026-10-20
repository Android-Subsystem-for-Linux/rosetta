//! 原生代码映射和信号侧只读索引。发布后的字节只允许一种修改:
//! 双映射代码里把出口预留的 NOP 原子地改成 B(延迟直连,见 lifecycle)。

use crate::{
    abi::HostAddress,
    translate::{Emission, FaultRecipe, RecoveryState},
};
#[cfg(any(target_os = "linux", target_os = "android"))]
use rustix::fs::{MemfdFlags, ftruncate, memfd_create};
use rustix::mm::{self, MapFlags, MprotectFlags, ProtFlags};
use std::{
    collections::{BTreeMap, BTreeSet},
    ptr::NonNull,
    sync::{
        Arc, Mutex,
        atomic::{AtomicPtr, AtomicUsize, Ordering},
    },
};

const DOMAIN_BYTES: usize = 16 << 20;
const PAGE_BYTES: usize = 4096;

/// demand-zero 原子表。大逻辑窗口不会因初始化根/叶表就提交全部物理页。
pub struct AtomicWords {
    mapping: NonNull<u8>,
    address: NonNull<core::sync::atomic::AtomicU64>,
    count: usize,
    length: usize,
}
unsafe impl Send for AtomicWords {}
unsafe impl Sync for AtomicWords {}
impl AtomicWords {
    pub fn zeroed(count: usize) -> Result<Self, MemoryError> {
        // 根/叶表的相邻保护页保留取指错误的故障出口,不在生成码中
        // 增加地址范围判断。宿主编译检查也可用于 16 KiB 页的 macOS。
        let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) })
            .ok()
            .filter(|page| page.is_power_of_two())
            .ok_or(MemoryError::TooLarge)?;
        let bytes = count.checked_mul(8).ok_or(MemoryError::TooLarge)?;
        let length = bytes.checked_add(page - 1).ok_or(MemoryError::TooLarge)? & !(page - 1);
        if length == 0 {
            return Err(MemoryError::TooLarge);
        }
        let reserved = length
            .checked_add(page.checked_mul(2).ok_or(MemoryError::TooLarge)?)
            .ok_or(MemoryError::TooLarge)?;
        // 匿名映射由内核保证全零,全零是 AtomicU64 的合法初始表示。
        let mapping = unsafe {
            mm::mmap_anonymous(
                core::ptr::null_mut(),
                reserved,
                ProtFlags::empty(),
                MapFlags::PRIVATE,
            )?
        };
        let address = unsafe { mapping.cast::<u8>().add(page).cast() };
        if let Err(error) =
            unsafe { mm::mprotect(address, length, MprotectFlags::READ | MprotectFlags::WRITE) }
        {
            let _ = unsafe { mm::munmap(mapping, reserved) };
            return Err(error.into());
        }
        Ok(Self {
            mapping: NonNull::new(mapping.cast()).expect("原子表映射非空"),
            address: NonNull::new(address.cast()).expect("原子表非空"),
            count,
            length: reserved,
        })
    }
    pub fn words(&self) -> &[core::sync::atomic::AtomicU64] {
        // SAFETY: 映射具有稳定地址、充分对齐和已初始化字节,直到 self 析构。
        unsafe { core::slice::from_raw_parts(self.address.as_ptr(), self.count) }
    }
    pub fn address(&self) -> HostAddress {
        HostAddress(self.address.as_ptr() as u64)
    }
}
impl Drop for AtomicWords {
    fn drop(&mut self) {
        let _ = unsafe { mm::munmap(self.mapping.as_ptr().cast(), self.length) };
    }
}

/// 代码页的 DBT 写保护标记。信号侧只读原子根/位,不查 Mutex。
/// 叶页由所有者与信号读者计数保护;修改/回收在冷路径承担。
pub struct ProtectedPages {
    capacity: u64,
    root: AtomicWords,
    readers: AtomicUsize,
    leaves: Mutex<ProtectionOwnership>,
}
struct ProtectionOwnership {
    live: BTreeMap<usize, AtomicWords>,
    retired: Vec<AtomicWords>,
}
impl ProtectedPages {
    const LEAF_PAGES: u64 = 4096;
    pub fn new(capacity: u64) -> Result<Self, MemoryError> {
        let pages = capacity.checked_add(4095).ok_or(MemoryError::TooLarge)? / 4096;
        let roots = pages.div_ceil(Self::LEAF_PAGES).max(1);
        Ok(Self {
            capacity,
            root: AtomicWords::zeroed(usize::try_from(roots).map_err(|_| MemoryError::TooLarge)?)?,
            readers: AtomicUsize::new(0),
            leaves: Mutex::new(ProtectionOwnership {
                live: BTreeMap::new(),
                retired: Vec::new(),
            }),
        })
    }
    pub fn contains(&self, address: u64) -> bool {
        if address >= self.capacity {
            return false;
        }
        let page = address / 4096;
        let root = (page / Self::LEAF_PAGES) as usize;
        let bit = page % Self::LEAF_PAGES;
        self.readers.fetch_add(1, Ordering::SeqCst);
        let leaf = self.root.words()[root].load(Ordering::SeqCst);
        let value = if leaf == 0 {
            0
        } else {
            let words = leaf as *const core::sync::atomic::AtomicU64;
            // 能看见旧根的读者在回收零检查之前已登记。摘下的叶
            // 留在 retired,直到所有这种读者完成,信号侧不等待。
            unsafe { (&*words.add((bit / 64) as usize)).load(Ordering::Acquire) }
        };
        self.readers.fetch_sub(1, Ordering::SeqCst);
        value & (1u64 << (bit % 64)) != 0
    }
    pub fn set(&self, address: u64, protected: bool) -> Result<(), MemoryError> {
        if address >= self.capacity {
            return Err(MemoryError::TooLarge);
        }
        let page = address / 4096;
        let root = (page / Self::LEAF_PAGES) as usize;
        let bit = page % Self::LEAF_PAGES;
        let mut leaves = self.leaves.lock().expect("代码保护表损坏");
        if self.readers.load(Ordering::SeqCst) == 0 {
            leaves.retired.clear();
        }
        if let std::collections::btree_map::Entry::Vacant(e) = leaves.live.entry(root) {
            if !protected {
                return Ok(());
            }
            let leaf = AtomicWords::zeroed((Self::LEAF_PAGES / 64) as usize)?;
            let address = leaf.address().0;
            e.insert(leaf);
            self.root.words()[root].store(address, Ordering::SeqCst);
        }
        let word = &leaves.live[&root].words()[(bit / 64) as usize];
        if protected {
            word.fetch_or(1u64 << (bit % 64), Ordering::Release);
        } else {
            word.fetch_and(!(1u64 << (bit % 64)), Ordering::Release);
        }
        if !protected
            && leaves.live[&root]
                .words()
                .iter()
                .all(|word| word.load(Ordering::Acquire) == 0)
        {
            self.root.words()[root].store(0, Ordering::SeqCst);
            let leaf = leaves.live.remove(&root).expect("已登记保护叶");
            leaves.retired.push(leaf);
        }
        if self.readers.load(Ordering::SeqCst) == 0 {
            leaves.retired.clear();
        }
        Ok(())
    }
}

#[cfg(test)]
mod protection_tests {
    use super::*;
    #[test]
    fn sparse_pages_do_not_alias_and_clear_the_exact_page() {
        let index = ProtectedPages::new(1 << 40).unwrap();
        for page in [0, 0x1000, 0x1000000, (1 << 40) - 4096] {
            index.set(page, true).unwrap();
            assert!(index.contains(page + 4095));
        }
        assert!(!index.contains(0x2000));
        assert!(!index.contains(1 << 40));
        index.set(0x1000, false).unwrap();
        assert!(!index.contains(0x1001));
        assert!(index.contains(0));
    }
    #[test]
    fn clearing_last_bit_reclaims_the_leaf_after_readers_quiesce() {
        let index = ProtectedPages::new(1 << 40).unwrap();
        index.set(0x1000, true).unwrap();
        index.readers.fetch_add(1, Ordering::SeqCst);
        index.set(0x1000, false).unwrap();
        assert!(index.leaves.lock().unwrap().live.is_empty());
        assert_eq!(index.leaves.lock().unwrap().retired.len(), 1);
        index.readers.fetch_sub(1, Ordering::SeqCst);
        index.set(0x1000000, true).unwrap();
        assert!(index.leaves.lock().unwrap().retired.is_empty());
    }
}

#[derive(Debug, thiserror::Error)]
pub enum MemoryError {
    #[error("原生代码映射: {0}")]
    Os(#[from] rustix::io::Errno),
    #[error("发射物超过代码域容量")]
    TooLarge,
}

struct Segment {
    write: NonNull<u8>,
    execute: NonNull<u8>,
    length: usize,
    dual: bool,
}

// 每个段的写入只发生在 CodeArena 的互斥区,且仅写尚未发布的范围。
// 已发布范围只读,段的 Arc 保持两个映射存活。
unsafe impl Send for Segment {}
unsafe impl Sync for Segment {}

impl Segment {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn dual(length: usize) -> Result<Self, MemoryError> {
        let fd = memfd_create(c"a64-code", MemfdFlags::CLOEXEC)?;
        ftruncate(&fd, length as u64)?;
        // SAFETY: 空地址由内核选址,新映射没有 Rust 引用。
        let write = unsafe {
            mm::mmap(
                core::ptr::null_mut(),
                length,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::SHARED,
                &fd,
                0,
            )?
        };
        let execute = unsafe {
            mm::mmap(
                core::ptr::null_mut(),
                length,
                ProtFlags::READ | ProtFlags::EXEC,
                MapFlags::SHARED,
                &fd,
                0,
            )
        };
        match execute {
            Ok(execute) => Ok(Self {
                write: NonNull::new(write.cast()).expect("mmap 非空"),
                execute: NonNull::new(execute.cast()).expect("mmap 非空"),
                length,
                dual: true,
            }),
            Err(error) => {
                // SAFETY: write 尚未发布,没有引用或执行者。
                let _ = unsafe { mm::munmap(write, length) };
                Err(error.into())
            }
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    fn dual(_length: usize) -> Result<Self, MemoryError> {
        Err(rustix::io::Errno::NOSYS.into())
    }

    fn single(length: usize) -> Result<Self, MemoryError> {
        // 单映射只用于全新的页,发布前 RW→RX,以后从不翻回 RW。
        let address = unsafe {
            mm::mmap_anonymous(
                core::ptr::null_mut(),
                length,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::PRIVATE,
            )?
        };
        let address = NonNull::new(address.cast()).expect("mmap 非空");
        Ok(Self {
            write: address,
            execute: address,
            length,
            dual: false,
        })
    }
}

impl Drop for Segment {
    fn drop(&mut self) {
        // 最后一个 Arc 消失意味着此段没有 CodeLease;运行时必须在执行者
        // 静止后才释放最后的租约。地址只由本对象拥有。
        unsafe {
            let _ = mm::munmap(self.write.as_ptr().cast(), self.length);
            if self.dual {
                let _ = mm::munmap(self.execute.as_ptr().cast(), self.length);
            }
        }
    }
}

struct Allocation {
    segment: Arc<Segment>,
    cursor: usize,
}

/// 持有已发布代码的生命周期。不能从租约直接调用代码;执行入口集中在 asm。
#[derive(Clone)]
pub struct CodeLease {
    segment: Arc<Segment>,
    offset: usize,
    length: usize,
}

impl CodeLease {
    pub fn address(&self) -> HostAddress {
        HostAddress(self.segment.execute.as_ptr() as u64 + self.offset as u64)
    }
    pub fn length(&self) -> usize {
        self.length
    }
    /// 已发布代码只允许这一种修改:把出口首字的 NOP 换成 B。两者都属于
    /// A64 允许并发修改与执行的指令集合(ARM ARM B2.2.5),其他核在同步
    /// 前执行旧 NOP 仍走原槽路径,结果相同。单映射段不可写,返回 false。
    pub(crate) fn patch_branch(&self, offset: usize, word: u32) -> bool {
        const NOP: u32 = 0xd503201f;
        if !self.segment.dual
            || word & 0xfc00_0000 != 0x1400_0000
            || !offset.is_multiple_of(4)
            || offset.checked_add(4).is_none_or(|end| end > self.length)
        {
            return false;
        }
        let at = self.offset + offset;
        // SAFETY: 写别名在 segment 生命周期内有效;调用方持有发布器互斥区,
        // 不会与其他写者并发,且只修改一个对齐的 32 位指令字。
        let slot = unsafe {
            core::sync::atomic::AtomicU32::from_ptr(self.segment.write.as_ptr().add(at).cast())
        };
        if slot
            .compare_exchange(
                NOP,
                word,
                core::sync::atomic::Ordering::Release,
                core::sync::atomic::Ordering::Relaxed,
            )
            .is_err()
        {
            return false;
        }
        // SAFETY: 两个别名指向同一页,范围在租约内。
        unsafe {
            synchronize_code(
                self.segment.write.as_ptr().add(at),
                self.segment.execute.as_ptr().add(at),
                4,
            )
        };
        true
    }
    pub(crate) fn slice(&self, offset: usize, length: usize) -> Result<Self, MemoryError> {
        if length == 0
            || !offset.is_multiple_of(4)
            || !length.is_multiple_of(4)
            || offset
                .checked_add(length)
                .is_none_or(|end| end > self.length)
        {
            return Err(MemoryError::TooLarge);
        }
        Ok(Self {
            segment: Arc::clone(&self.segment),
            offset: self.offset + offset,
            length,
        })
    }
}

pub struct CodeArena {
    allocation: Mutex<AllocationState>,
}

struct AllocationState {
    current: Option<Allocation>,
    single: bool,
}

impl Default for CodeArena {
    fn default() -> Self {
        Self {
            allocation: Mutex::new(AllocationState {
                current: None,
                single: false,
            }),
        }
    }
}

impl CodeArena {
    /// materialize 在原生地址已知、代码仍未发布时解析 PIC 字面量。
    pub fn publish<E>(
        &self,
        words: &[u32],
        materialize: impl FnOnce(HostAddress, &mut [u32]) -> Result<(), E>,
    ) -> Result<CodeLease, PublishError<E>> {
        let bytes = words
            .len()
            .checked_mul(4)
            .ok_or(PublishError::Memory(MemoryError::TooLarge))?;
        if bytes == 0 || bytes > DOMAIN_BYTES {
            return Err(PublishError::Memory(MemoryError::TooLarge));
        }
        let mut allocation = self.allocation.lock().expect("代码域分配器损坏");
        if allocation.single {
            let length = (bytes + PAGE_BYTES - 1) & !(PAGE_BYTES - 1);
            let segment = Arc::new(Segment::single(length).map_err(PublishError::Memory)?);
            return Self::write(segment, 0, words, materialize);
        }
        let aligned = bytes
            .checked_add(15)
            .ok_or(PublishError::Memory(MemoryError::TooLarge))?
            & !15;
        if allocation
            .current
            .as_ref()
            .is_none_or(|a| a.cursor + aligned > a.segment.length)
        {
            match Segment::dual(DOMAIN_BYTES) {
                Ok(segment) => {
                    allocation.current = Some(Allocation {
                        segment: Arc::new(segment),
                        cursor: 0,
                    })
                }
                Err(MemoryError::Os(
                    rustix::io::Errno::ACCESS | rustix::io::Errno::PERM | rustix::io::Errno::NOSYS,
                )) => {
                    // 权限/机制在同一进程内固定。后续不再为每个块重试
                    // 一次会失败的 memfd RX 映射。
                    allocation.single = true;
                    let length = (bytes + PAGE_BYTES - 1) & !(PAGE_BYTES - 1);
                    let segment = Arc::new(Segment::single(length).map_err(PublishError::Memory)?);
                    return Self::write(segment, 0, words, materialize);
                }
                Err(error) => return Err(PublishError::Memory(error)),
            }
        }
        let current = allocation.current.as_mut().expect("已分配代码域");
        let offset = current.cursor;
        // 即使重定位失败也不再使用该范围,避免失败处理与发布拥有两种所有权。
        current.cursor += aligned;
        Self::write(Arc::clone(&current.segment), offset, words, materialize)
    }

    fn write<E>(
        segment: Arc<Segment>,
        offset: usize,
        words: &[u32],
        materialize: impl FnOnce(HostAddress, &mut [u32]) -> Result<(), E>,
    ) -> Result<CodeLease, PublishError<E>> {
        let length = words.len() * 4;
        let address = HostAddress(segment.execute.as_ptr() as u64 + offset as u64);
        // SAFETY: 分配器为这段范围提供唯一写权限,且尚未向跳转表发布。
        let output = unsafe {
            core::slice::from_raw_parts_mut(
                segment.write.as_ptr().add(offset).cast::<u32>(),
                words.len(),
            )
        };
        output.copy_from_slice(words);
        materialize(address, output).map_err(PublishError::Relocation)?;
        if !segment.dual {
            // SAFETY: 单映射为独占新页;没有任何已发布代码需要同时执行。
            unsafe {
                mm::mprotect(
                    segment.write.as_ptr().cast(),
                    segment.length,
                    MprotectFlags::READ | MprotectFlags::EXEC,
                )
            }
            .map_err(|e| PublishError::Memory(e.into()))?;
        }
        // SAFETY: 两个区间均仍由 segment 拥有,写入在当前线程完成。
        unsafe {
            synchronize_code(
                segment.write.as_ptr().add(offset),
                segment.execute.as_ptr().add(offset),
                length,
            )
        };
        Ok(CodeLease {
            segment,
            offset,
            length,
        })
    }
}

#[derive(Debug)]
pub enum PublishError<E> {
    Memory(MemoryError),
    Relocation(E),
}

/// 刷新两个别名:先清写入别名的数据缓存,再失效执行别名的指令缓存。
#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "linux", target_os = "android")
))]
unsafe fn synchronize_code(write: *const u8, execute: *const u8, length: usize) {
    let ctr: u64;
    unsafe {
        core::arch::asm!("mrs {ctr}, ctr_el0", ctr=out(reg) ctr, options(nostack, preserves_flags));
    }
    if ctr & (1 << 28) == 0 {
        let line = 4usize << ((ctr >> 16) & 15);
        let mut cursor = write as usize & !(line - 1);
        let end = write as usize + length;
        while cursor < end {
            unsafe {
                core::arch::asm!("dc cvau, {address}", address=in(reg) cursor, options(nostack, preserves_flags));
            }
            cursor += line;
        }
    }
    unsafe {
        core::arch::asm!("dsb ish", options(nostack, preserves_flags));
    }
    if ctr & (1 << 29) == 0 {
        let line = 4usize << (ctr & 15);
        let mut cursor = execute as usize & !(line - 1);
        let end = execute as usize + length;
        while cursor < end {
            unsafe {
                core::arch::asm!("ic ivau, {address}", address=in(reg) cursor, options(nostack, preserves_flags));
            }
            cursor += line;
        }
        unsafe {
            core::arch::asm!("dsb ish", options(nostack, preserves_flags));
        }
    }
    unsafe {
        core::arch::asm!("isb", options(nostack, preserves_flags));
    }
}

#[cfg(target_os = "macos")]
unsafe fn synchronize_code(write: *const u8, execute: *const u8, length: usize) {
    // Darwin 不开放 Linux 使用的 CTR_EL0 路径。宿主缓存检查走 SDK
    // 的原生维护接口；Android 仍使用上述双别名 A64 同步序列。
    #[allow(
        non_camel_case_types,
        non_snake_case,
        non_upper_case_globals,
        dead_code
    )]
    mod apple {
        include!(concat!(env!("OUT_DIR"), "/ffi_apple_cache.rs"));
    }
    unsafe {
        apple::sys_dcache_flush(write.cast_mut().cast(), length);
        apple::sys_icache_invalidate(execute.cast_mut().cast(), length);
    }
}

#[cfg(not(any(
    target_os = "macos",
    all(
        target_arch = "aarch64",
        any(target_os = "linux", target_os = "android")
    )
)))]
unsafe fn synchronize_code(_write: *const u8, _execute: *const u8, _length: usize) {}

const FAULT_BUCKETS: usize = 16384;

struct FaultNode {
    next: *mut FaultNode,
    start: u64,
    end: u64,
    emission: Arc<Emission>,
    // 索引持有代码租约,因此旧代码的最后一个信号现场仍可回译。
    _code: CodeLease,
}

unsafe impl Send for FaultNode {}
unsafe impl Sync for FaultNode {}

#[expect(
    clippy::vec_box,
    reason = "published FaultNode pointers must remain stable when ownership vectors grow"
)]
struct FaultOwnership {
    live: BTreeMap<usize, Vec<Box<FaultNode>>>,
    retired: Vec<Box<FaultNode>>,
}

/// 节点发布后不可变。读侧借用带计数保护,移除的旧索引延迟回收。
pub struct FaultIndex {
    buckets: Box<[AtomicPtr<FaultNode>]>,
    readers: AtomicUsize,
    owned: Mutex<FaultOwnership>,
}

impl Default for FaultIndex {
    fn default() -> Self {
        Self {
            buckets: (0..FAULT_BUCKETS)
                .map(|_| AtomicPtr::new(core::ptr::null_mut()))
                .collect(),
            readers: AtomicUsize::new(0),
            owned: Mutex::new(FaultOwnership {
                live: BTreeMap::new(),
                retired: Vec::new(),
            }),
        }
    }
}

impl FaultIndex {
    fn bucket(page: u64) -> usize {
        ((page >> 12).wrapping_mul(0x9e3779b97f4a7c15) >> 50) as usize
    }

    pub fn publish(&self, emission: Arc<Emission>, code: CodeLease) {
        let start = code.address().0;
        let end = start + code.length() as u64;
        let mut owned = self.owned.lock().expect("故障索引发布器损坏");
        for page in (start & !4095..end).step_by(PAGE_BYTES) {
            let index = Self::bucket(page);
            let bucket = &self.buckets[index];
            let mut node = Box::new(FaultNode {
                next: core::ptr::null_mut(),
                start,
                end,
                emission: Arc::clone(&emission),
                _code: code.clone(),
            });
            let address = &mut *node as *mut FaultNode;
            let mut old = bucket.load(Ordering::SeqCst);
            loop {
                node.next = old;
                match bucket.compare_exchange_weak(old, address, Ordering::SeqCst, Ordering::SeqCst)
                {
                    Ok(_) => break,
                    Err(actual) => old = actual,
                }
            }
            owned.live.entry(index).or_default().push(node);
        }
    }

    /// 可在信号上下文使用:只有 acquire 读取和不可变节点遍历。
    pub fn lookup(&self, native_pc: HostAddress) -> Option<FaultLookup<'_>> {
        self.readers.fetch_add(1, Ordering::SeqCst);
        let mut node = self.buckets[Self::bucket(native_pc.0)].load(Ordering::SeqCst);
        while !node.is_null() {
            // SAFETY: 先进入读侧临界区再读根,旧根节点由 retired 保留。
            let current = unsafe { &*node };
            if native_pc.0 >= current.start && native_pc.0 < current.end {
                let offset = (native_pc.0 - current.start) as u32;
                let index = current
                    .emission
                    .fault_recipes
                    .partition_point(|recipe| recipe.end <= offset);
                if let Some(recipe) = current
                    .emission
                    .fault_recipes
                    .get(index)
                    .filter(|recipe| recipe.start <= offset && offset < recipe.end)
                {
                    let Some(state) = current
                        .emission
                        .recovery_states
                        .get(recipe.state_index as usize)
                    else {
                        break;
                    };
                    return Some(FaultLookup {
                        owner: self,
                        recipe: NonNull::from(recipe),
                        state: NonNull::from(state),
                    });
                }
                break;
            }
            node = current.next;
        }
        self.readers.fetch_sub(1, Ordering::SeqCst);
        None
    }

    /// 执行闸的写锁已阻止旧代码继续执行后摘除索引。索引本身仍独立
    /// 保护信号读者,不会因信号正好借用了旧元数据而提前释放它。
    pub fn retire(&self, ranges: &BTreeMap<u64, u64>) {
        let mut ownership = self.owned.lock().expect("故障索引发布器损坏");
        // 发布时已知代码范围,局部退役不必遍历所有活节点寻找所属桶。
        let affected: BTreeSet<usize> = ranges
            .iter()
            .flat_map(|(&start, &length)| {
                let end = start.checked_add(length).expect("已发布原生代码范围");
                (start & !4095..end).step_by(PAGE_BYTES)
            })
            .map(Self::bucket)
            .collect();
        for index in affected {
            let Some(old) = ownership.live.remove(&index) else {
                continue;
            };
            let mut replacement = Vec::new();
            let mut head = core::ptr::null_mut();
            for node in &old {
                if ranges.contains_key(&node.start) {
                    continue;
                }
                let mut copy = Box::new(FaultNode {
                    next: head,
                    start: node.start,
                    end: node.end,
                    emission: Arc::clone(&node.emission),
                    _code: node._code.clone(),
                });
                head = &mut *copy as *mut FaultNode;
                replacement.push(copy);
            }
            self.buckets[index].store(head, Ordering::SeqCst);
            if !replacement.is_empty() {
                ownership.live.insert(index, replacement);
            }
            ownership.retired.extend(old);
        }
        // SeqCst 保证:能看到旧根的读者,其计数递增必定先于这里的零检查。
        if self.readers.load(Ordering::SeqCst) == 0 {
            ownership.retired.clear();
        }
    }
}

#[cfg(test)]
mod fault_tests {
    use super::*;
    use crate::{
        abi::GuestPc,
        arena::table::Geometry,
        translate::{EntryContract, block},
    };

    #[test]
    fn local_retirement_covers_cross_page_code_and_keeps_borrowed_and_unrelated_nodes() {
        let arena = CodeArena::default();
        let index = FaultIndex::default();
        let publish = |pc, padding| {
            let mut emission = block::compile(
                GuestPc(pc),
                &[0xf9400020, 0xd4000001],
                EntryContract::canonical(None),
                Geometry::for_capacity(1 << 20).unwrap(),
            )
            .unwrap();
            // 块尾未执行的填充也属于租约,它跨越的索引页同样必须摘除。
            emission
                .code
                .resize(emission.code.len() + padding, 0xd503201f);
            let emission = Arc::new(emission);
            let code = arena
                .publish(&emission.code, |_, _| Ok::<_, ()>(()))
                .unwrap();
            let fault_pc =
                HostAddress(code.address().0 + u64::from(emission.fault_recipes[0].start));
            index.publish(Arc::clone(&emission), code.clone());
            (code, fault_pc)
        };
        let (neighbor, neighbor_fault) = publish(0x20000, 0);
        let (target, target_fault) = publish(0x10000, 2048);
        assert!(target.length() > PAGE_BYTES);
        // 跨过目标的最后一页,确保另一个节点属于未受影响的桶。
        let padding = arena
            .publish(&vec![0xd503201f; 2048], |_, _| Ok::<_, ()>(()))
            .unwrap();
        let (unrelated, unrelated_fault) = publish(0x30000, 0);
        let bucket = FaultIndex::bucket(unrelated.address().0);
        let old_root = index.buckets[bucket].load(Ordering::SeqCst);
        let borrowed = index.lookup(target_fault).unwrap();
        let original_pc = borrowed.guest_pc;
        let original_state = borrowed.recovery().clone();
        let state_address = borrowed.recovery() as *const RecoveryState;
        index.retire(&BTreeMap::from([(
            target.address().0,
            target.length() as u64,
        )]));
        assert!(index.lookup(target_fault).is_none());
        assert_eq!(borrowed.guest_pc, original_pc);
        assert_eq!(borrowed.recovery(), &original_state);
        assert_eq!(borrowed.recovery() as *const RecoveryState, state_address);
        assert!(index.lookup(neighbor_fault).is_some());
        assert!(index.lookup(unrelated_fault).is_some());
        assert_eq!(index.buckets[bucket].load(Ordering::SeqCst), old_root);
        assert!(
            index
                .owned
                .lock()
                .unwrap()
                .live
                .values()
                .flatten()
                .all(|node| node.start != target.address().0)
        );
        assert!(!index.owned.lock().unwrap().retired.is_empty());
        drop(borrowed);
        index.retire(&BTreeMap::new());
        assert!(index.owned.lock().unwrap().retired.is_empty());
        drop((neighbor, unrelated, padding));
    }
}

pub struct FaultLookup<'a> {
    owner: &'a FaultIndex,
    recipe: NonNull<FaultRecipe>,
    state: NonNull<RecoveryState>,
}
impl FaultLookup<'_> {
    pub fn recovery(&self) -> &RecoveryState {
        // SAFETY: 和站点一样,恢复状态由读者计数保护的 Emission 拥有。
        unsafe { self.state.as_ref() }
    }
}
impl core::ops::Deref for FaultLookup<'_> {
    type Target = FaultRecipe;
    fn deref(&self) -> &FaultRecipe {
        unsafe { self.recipe.as_ref() }
    }
}
impl Drop for FaultLookup<'_> {
    fn drop(&mut self) {
        self.owner.readers.fetch_sub(1, Ordering::SeqCst);
    }
}
