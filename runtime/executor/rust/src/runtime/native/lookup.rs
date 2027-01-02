use super::table::Region;
use crate::{
    source::Isa,
    state::{Frame, JumpLayout},
};
use std::{
    io,
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicU64, Ordering},
    },
};

/// 一个执行线程的出口查找缓存，三种 ISA 各 `2^LOOKUP_BITS` 项。每项是取反的
/// guest PC 与入口：生成码在动态出口先比对这一项，不中才走两级跳转表，查到后由
/// 本线程写回这一项（对应 QEMU 的 tb_jmp_cache、FEX 的每线程 L1 查找缓存）。热目标
/// 集中在几十页内，不像跳转表的叶那样按 guest 地址铺开。
///
/// 只有所属线程写入口与 PC；其他线程撤销或替换跳转表项后只把 PC 写成空值，
/// 所属线程读到的一对值只会是自己写的那一对，或 PC 已被清空。撤销与写回的竞态
/// 见 [`Self::forget`]。
pub(in crate::runtime) struct LookupCache {
    region: Region,
    /// 64 字节对齐的 16 项 `bridge_return` 返回缓存（256 B = 4 缓存行），每项为 `(!pc, entry)`；
    /// `bridge_return` 保证 `pc < 2^47`，`!pc` 高 17 位全 1，`0` 永不匹配合法 `!pc`。
    return_cache: ReturnCache,
    /// 64 字节对齐的 32 项 x86/x64 `CALL`/`RET` 返回地址栈（512 B = 8 缓存行），每项为
    /// `(expected_guest_pc, host_ret_pad)`；空槽标签恒为 [`CALL_STACK_VACANT`]（最高位为 1），
    /// 合法 `expected_guest_pc < 2^GUEST_BITS` 高位全 0，永不误配。
    call_stack: CallStack,
    /// 缓存里的入口属于哪一组跳转表（[`super::JumpTables`] 的 id）；0 表示没有。
    /// 只由所属线程在入场前改写。
    tables: AtomicU64,
}

/// 写入 `Frame` 的查找与返回缓存基址集合。
#[derive(Clone, Copy, Debug)]
pub(in crate::runtime) struct LookupBases {
    pub lookup: [u64; Isa::COUNT],
    pub return_cache: u64,
}

const ENTRIES: usize = 1 << JumpLayout::LOOKUP_BITS;
const RETURN_ENTRIES: usize = 16;
const CALL_STACK_ENTRIES: usize = 32;
/// 空返回地址栈槽标签（bit 63 = 1）；`CALL` 仅压入 `< 2^GUEST_BITS` 的规范返回地址，永不冲突。
const CALL_STACK_VACANT: u64 = 1u64 << 63;

#[repr(C, align(64))]
struct CallStack([AtomicU64; CALL_STACK_ENTRIES * 2]);

impl CallStack {
    fn new() -> Self {
        Self(core::array::from_fn(|index| {
            AtomicU64::new(if index.is_multiple_of(2) {
                CALL_STACK_VACANT
            } else {
                0
            })
        }))
    }

    fn base(&self) -> u64 {
        self.0.as_ptr() as u64
    }

    fn clear(&self) {
        for index in 0..CALL_STACK_ENTRIES {
            self.0[index * 2].store(CALL_STACK_VACANT, Ordering::Relaxed);
        }
    }
}

const _: () = assert!(core::mem::align_of::<CallStack>() == 64);
const _: () = assert!(core::mem::size_of::<CallStack>() == 512);

#[repr(C, align(64))]
struct ReturnCache([AtomicU64; RETURN_ENTRIES * 2]);

impl ReturnCache {
    const fn new() -> Self {
        Self([const { AtomicU64::new(0) }; RETURN_ENTRIES * 2])
    }

    const fn index(pc: u64) -> usize {
        ((pc ^ (pc >> 4)) & (RETURN_ENTRIES as u64 - 1)) as usize
    }

    fn pc(&self, index: usize) -> &AtomicU64 {
        &self.0[index * 2]
    }

    fn base(&self) -> u64 {
        self.0.as_ptr() as u64
    }

    fn clear(&self) {
        for slot in &self.0 {
            slot.store(0, Ordering::Relaxed);
        }
    }
}

const _: () = assert!(core::mem::align_of::<ReturnCache>() == 64);
const _: () = assert!(core::mem::size_of::<ReturnCache>() == 256);

/// 全部执行线程的查找缓存。跳转表项撤下或被替换时逐个清空对应项。
static CACHES: Mutex<Vec<Weak<LookupCache>>> = Mutex::new(Vec::new());

/// 每次 forget 以 SeqCst 递增：若执行线程在 table_exit 写回 !PC 之后、重读清空之前
/// 被信号中断，恢复路径发现该代际推进后清掉本线程缓存，避免残留已撤下的陈旧项。
static FORGET_EPOCH: AtomicU64 = AtomicU64::new(0);

const ALL_ISAS: [Isa; Isa::COUNT] = [Isa::A64, Isa::X64, Isa::X86];

impl LookupCache {
    fn new() -> io::Result<Self> {
        let cache = Self {
            // 每段按自身大小（256 KiB）对齐：x64/x86 生成码用 BFI 把 PC 低位直接插入基址。
            region: Region::aligned(2 * Isa::COUNT * ENTRIES, 16 * ENTRIES)?,
            return_cache: ReturnCache::new(),
            call_stack: CallStack::new(),
            tables: AtomicU64::new(0),
        };
        cache.reset_vacant();
        Ok(cache)
    }

    /// 为新执行线程建立并登记一份缓存。
    pub(in crate::runtime) fn register() -> io::Result<Arc<Self>> {
        let cache = Arc::new(Self::new()?);
        let mut caches = CACHES.lock().expect("lookup caches poisoned");
        caches.retain(|cache| cache.strong_count() != 0);
        caches.push(Arc::downgrade(&cache));
        Ok(cache)
    }

    fn live() -> Vec<Arc<Self>> {
        CACHES
            .lock()
            .expect("lookup caches poisoned")
            .iter()
            .filter_map(Weak::upgrade)
            .collect()
    }

    /// 未写过的页读出 0。取反后为全 1 的 PC 落在最后一项，只有最后一项需要显式写空值。
    fn reset_vacant(&self) {
        for isa in ALL_ISAS {
            self.pc(isa, ENTRIES - 1).store(
                JumpLayout::lookup_vacant(isa, ENTRIES - 1),
                Ordering::Relaxed,
            );
        }
    }

    fn pc(&self, isa: Isa, index: usize) -> &AtomicU64 {
        self.region
            .entry(2 * (Self::section(isa) * ENTRIES + index))
    }

    const fn section(isa: Isa) -> usize {
        Frame::isa_index(isa)
    }

    /// 所属线程入场前调用：缓存里是另一组表的入口时整体清空。返回写入 `Frame` 的各缓存基址。
    pub(in crate::runtime) fn bases(&self, tables: u64) -> io::Result<LookupBases> {
        if self.tables.load(Ordering::Relaxed) != tables {
            // SAFETY: 所属线程尚未进入生成码，不读取 region；并发 forget 仅向保持映射的匿名页写空值。
            unsafe { self.region.clear() }?;
            self.reset_vacant();
            self.return_cache.clear();
            self.call_stack.clear();
            self.tables.store(tables, Ordering::Relaxed);
        }
        Ok(LookupBases {
            lookup: ALL_ISAS.map(|isa| self.base(isa)),
            return_cache: self.return_cache.base(),
        })
    }

    pub(in crate::runtime) fn call_stack_base(&self) -> u64 {
        self.call_stack.base()
    }

    pub(in crate::runtime) fn clear_call_stack(&self) {
        self.call_stack.clear();
    }

    fn base(&self, isa: Isa) -> u64 {
        self.region.base() + (Self::section(isa) * ENTRIES * 16) as u64
    }

    fn empty_cache() -> &'static LookupCache {
        static EMPTY: OnceLock<LookupCache> = OnceLock::new();
        EMPTY.get_or_init(|| Self::new().expect("empty lookup cache"))
    }

    /// 没有跳转表的执行使用的缓存：生成码只在查表命中后写回，没有表就不会写，
    /// 全部项保持为空。
    pub(in crate::runtime) fn empty() -> LookupBases {
        let cache = Self::empty_cache();
        LookupBases {
            lookup: ALL_ISAS.map(|isa| cache.base(isa)),
            return_cache: cache.return_cache.base(),
        }
    }

    #[cfg(test)]
    pub(in crate::runtime) fn empty_call_stack() -> u64 {
        Self::empty_cache().call_stack.base()
    }

    /// 跳转表中 pc 的表项已经撤下或换成新入口之后调用，清空每个线程缓存的对应项。
    /// 生成码写回一项后先 DMB，再重读跳转表项，与写回的入口不同时清空这一项；这里
    /// 在改写跳转表与清空之间以 SeqCst 递增 FORGET_EPOCH（提供全屏障并通知中断恢复）。
    /// 两侧都有屏障，写回方要么重读到新表项，要么写回落在这次清空之前，被打断时则在
    /// 恢复路径清空整张缓存，不会留下指向已撤销产物的项。属于其他表的缓存也一并清空，
    /// 只多一次未命中。x86/x64 撤销同时清空全部活跃线程的 32 项返回地址栈，确保不会
    /// 经陈旧调用点落入已撤下的返回垫。
    pub(in crate::runtime) fn forget(isa: Isa, pc: u64) {
        FORGET_EPOCH.fetch_add(1, Ordering::SeqCst);
        let index = JumpLayout::lookup_index(isa, pc);
        let return_index = (isa == Isa::X64).then(|| ReturnCache::index(pc));
        let clear_call_stack = isa.is_x86_family();
        for cache in Self::live() {
            cache
                .pc(isa, index)
                .store(JumpLayout::lookup_vacant(isa, index), Ordering::Relaxed);
            if let Some(return_index) = return_index {
                cache
                    .return_cache
                    .pc(return_index)
                    .store(0, Ordering::Relaxed);
            }
            if clear_call_stack {
                cache.call_stack.clear();
            }
        }
    }

    pub(in crate::runtime) fn forget_epoch() -> u64 {
        FORGET_EPOCH.load(Ordering::Acquire)
    }

    pub(in crate::runtime) fn invalidate(&self) -> io::Result<()> {
        // SAFETY: 所属线程已退出生成码，不读取 region；并发 forget 仅向保持映射的匿名页写空值。
        unsafe { self.region.clear() }?;
        self.reset_vacant();
        self.return_cache.clear();
        self.call_stack.clear();
        Ok(())
    }

    /// tables 的代码区回收时调用，清空所有绑定该组表的线程查找缓存。
    ///
    /// # Safety
    /// 调用方须已排空全部使用 `tables` 的执行者，没有线程正在原生代码中读取对应缓存。
    pub(in crate::runtime) unsafe fn clear(tables: u64) -> io::Result<()> {
        for cache in Self::live() {
            if cache.tables.load(Ordering::Relaxed) == tables {
                // SAFETY: 沿用 `clear` 前提：使用 `tables` 的全部执行者已排空。
                unsafe { cache.region.clear() }?;
                cache.reset_vacant();
                cache.return_cache.clear();
                cache.call_stack.clear();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
