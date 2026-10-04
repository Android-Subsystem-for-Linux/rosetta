//! 发布期链接、前驱撤销和静止期回收。执行闸仅跨原生边界获取,
//! 不在基本块热路径加锁。发布后的代码永不修改。
#![forbid(unsafe_code)]

use super::{
    mem::{CodeArena, CodeLease, FaultIndex, MemoryError, PublishError, ProtectedPages},
    table::JumpTable,
};
use crate::{
    abi::{GuestPc, HostAddress},
    translate::{Constant, ContractId, Emission, ExitTarget, RelocationKind, RuntimeSymbol},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard,
        atomic::{AtomicU64, Ordering},
    },
};

/// 跳过轮询的链同时限制静态客体指令总数,不只限制块数。
const MAX_UNPOLLED_INSTRUCTIONS: u32 = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlockKey {
    pub pc: u64,
    pub contract: u32,
}
impl BlockKey {
    pub fn new(pc: GuestPc, contract: ContractId) -> Self {
        Self {
            pc: pc.0,
            contract: contract.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockId(u64);

pub struct Block {
    pub id: BlockId,
    pub emission: Arc<Emission>,
    code: CodeLease,
    unpolled: u32,
    dependencies: Vec<BlockKey>,
}
impl Block {
    pub fn address(&self) -> HostAddress {
        self.code.address()
    }
    pub fn key(&self) -> BlockKey {
        BlockKey::new(self.emission.guest_pc, self.emission.entry.id)
    }
}

pub trait Symbols {
    fn window_base(&self) -> u64;
    fn address(&self, symbol: RuntimeSymbol) -> Option<HostAddress>;
    /// 单执行线程可以沿用发布者的 ISB。共享引擎必须实现跨线程
    /// 取指同步,在入口槽可见之前完成。
    fn synchronize_publication(&self) -> Result<(), std::io::Error> {
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CacheError {
    #[error("代码缓存元数据: {0}")]
    Metadata(&'static str),
    #[error("代码映射: {0}")]
    Memory(#[from] MemoryError),
    #[error("缺少引擎符号 {0:?}")]
    Symbol(RuntimeSymbol),
    #[error("源码已改变,必须先撤销旧入口")]
    Changed,
    #[error("取消的发射物不能发布")]
    Cancelled,
    #[error("代码发布同步: {0}")]
    Synchronization(#[source] std::io::Error),
}

struct Published {
    next_id: u64,
    blocks: BTreeMap<BlockKey, Arc<Block>>,
    parents: BTreeMap<BlockKey, BTreeSet<BlockKey>>,
    raw_links: u64,
    slot_links: u64,
    sources: BTreeMap<u64, Arc<SourcePage>>,
    source_revision: u64,
    source_snapshot: Option<Arc<Vec<Arc<SourcePage>>>>,
}

/// 发布时建立页面快照,交接时只比较实际译过的字节。相同源页的多个
/// 入口契约共用一次读取;未译过的页内数据不属于代码一致性检查。
#[derive(Clone)]
pub struct SourcePage {
    pub pc: GuestPc,
    words: Box<[u32; 1024]>,
    ranges: Vec<std::ops::Range<usize>>,
    conflicted: bool,
    checked: bool,
    owners: BTreeMap<BlockKey, Arc<Emission>>,
}
impl SourcePage {
    fn new(pc: u64) -> Self {
        Self { pc: GuestPc(pc), words: Box::new([0; 1024]), ranges: Vec::new(),
            conflicted: false, checked: false, owners: BTreeMap::new() }
    }
    fn add_words(&mut self, emission: &Emission) {
        let start = self.pc.0.max(emission.guest_pc.0);
        let end = (self.pc.0 + 4096).min(emission.guest_pc.0 + u64::from(emission.source_bytes));
        let offset = ((start - self.pc.0) / 4) as usize;
        let source = ((start - emission.guest_pc.0) / 4) as usize;
        let count = ((end - start) / 4) as usize;
        let range = offset..offset + count;
        for old in &self.ranges {
            let overlap = old.start.max(range.start)..old.end.min(range.end);
            if overlap.start < overlap.end && self.words[overlap.clone()]
                != emission.source_words[source + overlap.start - offset..source + overlap.end - offset] {
                self.conflicted = true;
            }
        }
        self.words[range.clone()].copy_from_slice(&emission.source_words[source..source + count]);
        self.checked |= emission.source_check_resume.is_some();
        self.ranges.push(range);
        self.ranges.sort_unstable_by_key(|range| range.start);
        let mut merged: Vec<std::ops::Range<usize>> = Vec::new();
        for range in self.ranges.drain(..) {
            if let Some(last) = merged.last_mut() {
                if range.start <= last.end { last.end = last.end.max(range.end); continue; }
            }
            merged.push(range);
        }
        self.ranges = merged;
    }
    fn insert(&mut self, emission: Arc<Emission>) {
        self.add_words(&emission);
        self.owners.insert(BlockKey::new(emission.guest_pc, emission.entry.id), emission);
    }
    fn remove(&mut self, key: BlockKey) -> bool {
        if self.owners.remove(&key).is_some() {
            self.ranges.clear(); self.conflicted = false; self.checked = false;
            // 只在撤销受影响页面时重建;正常 syscall 不复制全部块。
            let owners: Vec<_> = self.owners.values().cloned().collect();
            for emission in owners { self.add_words(&emission); }
        }
        self.owners.is_empty()
    }
    pub fn changed(&self, actual: Option<&[u32]>) -> bool {
        self.conflicted || self.ranges.iter().any(|range|
            actual.and_then(|words| words.get(range.clone())) != Some(&self.words[range.clone()]))
    }
    pub fn changed_with(&self, mut equal: impl FnMut(usize, &[u32]) -> bool) -> bool {
        self.conflicted || self.ranges.iter().any(|range| !equal(range.start * 4, &self.words[range.clone()]))
    }
    pub fn checked(&self) -> bool { self.checked }
    pub fn strategies(&self) -> impl Iterator<Item = (u64, u64, bool)> + '_ {
        self.owners.values().map(|emission| (emission.guest_pc.0,
            u64::from(emission.source_bytes), emission.source_check_resume.is_some()))
    }
}
impl Published {
    fn insert_source(&mut self, emission: &Arc<Emission>) {
        self.source_revision += 1; self.source_snapshot = None;
        let end = emission.guest_pc.0 + u64::from(emission.source_bytes);
        for pc in (emission.guest_pc.0 & !4095..end).step_by(4096) {
            let page = self.sources.entry(pc).or_insert_with(|| Arc::new(SourcePage::new(pc)));
            Arc::make_mut(page).insert(Arc::clone(emission));
        }
    }
    fn remove_source(&mut self, emission: &Emission) {
        self.source_revision += 1; self.source_snapshot = None;
        let key = BlockKey::new(emission.guest_pc, emission.entry.id);
        let end = emission.guest_pc.0 + u64::from(emission.source_bytes);
        for pc in (emission.guest_pc.0 & !4095..end).step_by(4096) {
            if self.sources.get_mut(&pc).is_some_and(|page| Arc::make_mut(page).remove(key)) {
                self.sources.remove(&pc);
            }
        }
    }
}

pub struct ExecutableCache {
    capacity: u64,
    memory: CodeArena,
    faults: FaultIndex,
    protected: ProtectedPages,
    tables: Mutex<BTreeMap<u32, Arc<JumpTable>>>,
    published: Mutex<Published>,
    gate: RwLock<()>,
    generation: AtomicU64,
}

/// guard 的生命周期覆盖翻译读取、入口选择和 guest 执行;边界返回后
/// 才能释放,因此写侧不会与已进入的直连链并发回收。
pub struct Execution<'a> {
    cache: &'a ExecutableCache,
    _guard: RwLockReadGuard<'a, ()>,
}
pub struct Mutation<'a> {
    cache: &'a ExecutableCache,
    _guard: RwLockWriteGuard<'a, ()>,
}

impl ExecutableCache {
    pub fn new(capacity: u64) -> Result<Self, CacheError> {
        let table = Arc::new(JumpTable::new(capacity).map_err(CacheError::Metadata)?);
        Ok(Self {
            capacity,
            memory: CodeArena::default(),
            faults: FaultIndex::default(),
            protected: ProtectedPages::new(capacity)?,
            tables: Mutex::new(BTreeMap::from([(0, table)])),
            published: Mutex::new(Published {
                next_id: 1,
                blocks: BTreeMap::new(),
                parents: BTreeMap::new(),
                raw_links: 0,
                slot_links: 0,
                sources: BTreeMap::new(),
                source_revision: 1,
                source_snapshot: None,
            }),
            gate: RwLock::new(()),
            generation: AtomicU64::new(1),
        })
    }
    pub fn execution(&self) -> Execution<'_> {
        Execution {
            cache: self,
            _guard: self.gate.read().expect("代码执行闸损坏"),
        }
    }
    /// 调用前运行时须先请求正在执行的线程到达安全点,避免在无限循环
    /// 上等待写锁。这是调度动作,不能把 invalidate 当作异步中断。
    pub fn mutation(&self) -> Mutation<'_> {
        Mutation {
            cache: self,
            _guard: self.gate.write().expect("代码执行闸损坏"),
        }
    }
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }
    pub fn faults(&self) -> &FaultIndex {
        &self.faults
    }
    pub fn protected(&self) -> &ProtectedPages { &self.protected }
    fn table(&self, contract: ContractId) -> Result<Arc<JumpTable>, CacheError> {
        let mut tables = self.tables.lock().expect("代码跳转表损坏");
        if let Some(table) = tables.get(&contract.0) {
            return Ok(Arc::clone(table));
        }
        let table = Arc::new(JumpTable::new(self.capacity).map_err(CacheError::Metadata)?);
        tables.insert(contract.0, Arc::clone(&table));
        Ok(table)
    }
    pub fn root(&self) -> HostAddress {
        self.table(ContractId(0))
            .expect("默认跳转表已建立")
            .address()
    }
    pub fn counts(&self) -> (usize, u64, u64) {
        let published = self.published.lock().expect("代码登记表损坏");
        (
            published.blocks.len(),
            published.raw_links,
            published.slot_links,
        )
    }
}

impl Execution<'_> {
    pub fn generation(&self) -> u64 {
        self.cache.generation()
    }
    pub fn lookup(&self, key: BlockKey) -> Option<Arc<Block>> {
        self.cache
            .published
            .lock()
            .expect("代码登记表损坏")
            .blocks
            .get(&key)
            .cloned()
    }
    pub fn blocks(&self) -> Vec<Arc<Block>> {
        self.cache.published.lock().expect("代码登记表损坏").blocks.values().cloned().collect()
    }
    pub fn source_pages(&self, cursor: Option<&mut u64>) -> (u64, Arc<Vec<Arc<SourcePage>>>) {
        let mut published = self.cache.published.lock().expect("代码登记表损坏");
        if let Some(cursor) = cursor {
            let mut pages: Vec<_> = published.sources.range(*cursor..).take(128)
                .map(|(_, page)| Arc::clone(page)).collect();
            if pages.is_empty() { pages = published.sources.values().take(128).cloned().collect(); }
            *cursor = pages.last().map_or(0, |page| page.pc.0 + 4096);
            (published.source_revision, Arc::new(pages))
        } else {
            let snapshot = Arc::clone(published.source_snapshot.get_or_insert_with(|| Arc::new(Vec::new())));
            if snapshot.is_empty() && !published.sources.is_empty() {
                let snapshot = Arc::new(published.sources.values().cloned().collect());
                published.source_snapshot = Some(Arc::clone(&snapshot));
                (published.source_revision, snapshot)
            } else { (published.source_revision, snapshot) }
        }
    }
    pub fn publish(
        &self,
        emission: Emission,
        symbols: &impl Symbols,
    ) -> Result<Arc<Block>, CacheError> {
        emission.validate().map_err(CacheError::Metadata)?;
        let key = BlockKey::new(emission.guest_pc, emission.entry.id);
        let mut published = self.cache.published.lock().expect("代码发布器损坏");
        if let Some(existing) = published.blocks.get(&key) {
            if existing.emission.source_words == emission.source_words {
                return Ok(Arc::clone(existing));
            }
            return Err(CacheError::Changed);
        }
        let table = self.cache.table(emission.entry.id)?;
        let mut relocations = Vec::new();
        for relocation in &emission.relocations {
            let value = match relocation.kind {
                RelocationKind::Const(Constant::Scalar(value)) => value,
                RelocationKind::Const(Constant::GuestRelative(delta)) => {
                    emission.guest_pc.0.wrapping_add_signed(delta)
                }
                RelocationKind::Const(Constant::Runtime(RuntimeSymbol::JumpRoot)) => {
                    self.cache.root().0
                }
                RelocationKind::Const(Constant::Runtime(symbol)) => {
                    symbols.address(symbol).ok_or(CacheError::Symbol(symbol))?.0
                }
                RelocationKind::MapAddress(delta) => symbols
                    .window_base()
                    .wrapping_add(emission.guest_pc.0)
                    .wrapping_add_signed(delta),
                RelocationKind::BlockRelative(_) => {
                    relocations.push((relocation.offset, None, relocation.kind));
                    continue;
                }
                RelocationKind::Cancel => return Err(CacheError::Cancelled),
                // H 指向该契约的根,L 指向具体叶槽,两者都保持原始指针。
                RelocationKind::SlotHigh { contract, .. } => {
                    self.cache.table(contract)?.address().0
                }
                RelocationKind::SlotLow { target, contract } => {
                    self.cache
                        .table(contract)?
                        .slot_address(target)
                        .ok_or(CacheError::Metadata("入口槽地址无效"))?
                        .0
                }
            };
            relocations.push((relocation.offset, Some(value), relocation.kind));
        }
        let mut dependencies = Vec::new();
        let mut raw_links = 0;
        let mut slot_links = 0;
        let own_work = emission.instruction_budget;
        let mut unpolled = own_work;
        let result =
            self.cache
                .memory
                .publish(&emission.code, |base, code| -> Result<(), CacheError> {
                    for (offset, value, kind) in &relocations {
                        let value = match (value, kind) {
                            (Some(value), _) => *value,
                            (None, RelocationKind::BlockRelative(delta)) => {
                                base.0.wrapping_add_signed(*delta)
                            }
                            _ => return Err(CacheError::Metadata("重定位类型不完整")),
                        };
                        let index = *offset as usize / 4;
                        code[index] = value as u32;
                        code[index + 1] = (value >> 32) as u32;
                    }
                    for exit in &emission.exits {
                        if !exit.linkable {
                            continue;
                        }
                        let ExitTarget::Direct(target) = exit.target else {
                            continue;
                        };
                        let target_key = BlockKey::new(target, exit.contract.id);
                        let Some(destination) = published.blocks.get(&target_key) else {
                            slot_links += 1;
                            continue;
                        };
                        // 目标只来自更早的发布,因此无轮询直连图不可能构成环。
                        let skip_poll = destination.emission.source_check_resume.is_none()
                            && own_work.saturating_add(destination.unpolled)
                            <= MAX_UNPOLLED_INSTRUCTIONS;
                        let address = destination.address().0
                            + if skip_poll {
                                u64::from(destination.emission.body_offset)
                            } else {
                                0
                            };
                        let current = base.0 + u64::from(exit.offset);
                        let delta = i128::from(address) - i128::from(current);
                        if delta & 3 != 0 || !(-(1i128 << 27)..(1i128 << 27)).contains(&delta) {
                            slot_links += 1;
                            continue;
                        }
                        let index = exit.offset as usize / 4;
                        if index + 4 > code.len() {
                            return Err(CacheError::Metadata("直连出口不完整"));
                        }
                        code[index] = 0x14000000 | ((delta / 4) as u32 & 0x03ffffff);
                        code[index + 1..index + 4].fill(0xd503201f);
                        dependencies.push(target_key);
                        raw_links += 1;
                        if skip_poll {
                            unpolled = unpolled.max(own_work + destination.unpolled);
                        }
                    }
                    Ok(())
                });
        let code = match result {
            Ok(code) => code,
            Err(PublishError::Memory(error)) => return Err(error.into()),
            Err(PublishError::Relocation(error)) => return Err(error),
        };
        symbols
            .synchronize_publication()
            .map_err(CacheError::Synchronization)?;
        let id = BlockId(published.next_id);
        published.next_id += 1;
        let emission = Arc::new(emission);
        self.cache
            .faults
            .publish(Arc::clone(&emission), code.clone());
        let block = Arc::new(Block {
            id,
            emission,
            code,
            unpolled,
            dependencies,
        });
        for dependency in &block.dependencies {
            published
                .parents
                .entry(*dependency)
                .or_default()
                .insert(key);
        }
        published.raw_links += raw_links;
        published.slot_links += slot_links;
        published.insert_source(&block.emission);
        published.blocks.insert(key, Arc::clone(&block));
        table
            .publish(GuestPc(key.pc), None, block.address())
            .map_err(|_| CacheError::Metadata("入口重复发布"))?;
        Ok(block)
    }
}

impl Mutation<'_> {
    pub fn invalidate(&self, start: GuestPc, length: u64) -> usize {
        let end = start.0.saturating_add(length);
        let mut published = self.cache.published.lock().expect("代码登记表损坏");
        let mut dead: BTreeSet<BlockKey> = published
            .blocks
            .iter()
            .filter(|(key, block)| {
                key.pc < end && key.pc + u64::from(block.emission.source_bytes) > start.0
            })
            .map(|(key, _)| *key)
            .collect();
        let mut pending: Vec<BlockKey> = dead.iter().copied().collect();
        while let Some(key) = pending.pop() {
            if let Some(parents) = published.parents.get(&key) {
                for parent in parents {
                    if dead.insert(*parent) {
                        pending.push(*parent);
                    }
                }
            }
        }
        let mut native_starts = BTreeSet::new();
        for key in &dead {
            if let Some(block) = published.blocks.remove(key) {
                published.remove_source(&block.emission);
                self.cache
                    .table(ContractId(key.contract))
                    .expect("已发布块有跳转表")
                    .invalidate(GuestPc(key.pc));
                native_starts.insert(block.address().0);
                for child in &block.dependencies {
                    if let Some(parents) = published.parents.get_mut(child) {
                        parents.remove(key);
                    }
                }
                published.parents.remove(key);
            }
        }
        // 所有执行者均已退出读侧;旧 native PC 不再是合法续跑入口。
        self.cache.faults.retire(&native_starts);
        self.cache.generation.fetch_add(1, Ordering::Release);
        dead.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        arena::table::Geometry,
        translate::{EntryContract, block},
    };

    struct TestSymbols;
    impl Symbols for TestSymbols {
        fn window_base(&self) -> u64 {
            0
        }
        fn address(&self, _: RuntimeSymbol) -> Option<HostAddress> {
            Some(HostAddress(0x1000))
        }
    }

    #[test]
    fn source_page_checks_only_translated_ranges_and_retains_conflicting_contracts() {
        let geometry = Geometry::for_capacity(1 << 20).unwrap();
        let first = Arc::new(block::compile(GuestPc(0x10000), &[0xd503201f, 0xd4000001],
            EntryContract::canonical(None), geometry).unwrap());
        let other = Arc::new(block::compile(GuestPc(0x10040), &[0x91000400, 0xd4000001],
            EntryContract::canonical(None), geometry).unwrap());
        let mut page = SourcePage::new(0x10000);
        page.insert(Arc::clone(&first)); page.insert(Arc::clone(&other));
        let mut actual = vec![0u32; 1024];
        actual[..2].copy_from_slice(&first.source_words);
        actual[16..18].copy_from_slice(&other.source_words);
        actual[100] = 0xdeadbeef;
        assert!(!page.changed(Some(&actual)));
        assert!(page.changed(None));
        assert!(page.changed(Some(&actual[..17])));
        let mut conflict = (*first).clone();
        conflict.entry.id = ContractId(99);
        conflict.source_words[0] = 0x91000800;
        let key = BlockKey::new(conflict.guest_pc, conflict.entry.id);
        page.insert(Arc::new(conflict));
        assert!(page.changed(Some(&actual)));
        assert!(!page.remove(key));
        assert!(!page.changed(Some(&actual)));
        actual[16] ^= 1;
        assert!(page.changed(Some(&actual)));
    }

    #[test]
    fn source_index_retires_cross_page_snapshots_and_keeps_unaffected_owners() {
        let capacity = 1 << 20;
        let cache = ExecutableCache::new(capacity).unwrap();
        let geometry = Geometry::for_capacity(capacity).unwrap();
        {
            let execution = cache.execution();
            for pc in [0x10040, 0x10ffc] {
                let emission = block::compile(GuestPc(pc), &[0xd503201f, 0xd4000001],
                    EntryContract::canonical(None), geometry).unwrap();
                execution.publish(emission, &TestSymbols).unwrap();
            }
            let (_, pages) = execution.source_pages(None);
            let (revision, shared) = execution.source_pages(None);
            assert!(Arc::ptr_eq(&pages, &shared));
            let extra = block::compile(GuestPc(0x10080), &[0x91000400, 0xd4000001],
                EntryContract::canonical(None), geometry).unwrap();
            execution.publish(extra, &TestSymbols).unwrap();
            let (new_revision, replaced) = execution.source_pages(None);
            assert!(new_revision > revision);
            assert!(!Arc::ptr_eq(&pages, &replaced));
            let mut before = vec![0; 1024];
            before[16..18].copy_from_slice(&[0xd503201f, 0xd4000001]);
            before[1023] = 0xd503201f;
            assert!(!pages[0].changed(Some(&before)));
            assert!(replaced[0].changed(Some(&before)));
            assert_eq!(pages.iter().map(|page| page.pc.0).collect::<Vec<_>>(), [0x10000, 0x11000]);
        }
        assert_eq!(cache.mutation().invalidate(GuestPc(0x11000), 4), 1);
        let execution = cache.execution();
        let (_, pages) = execution.source_pages(None);
        assert_eq!(pages.len(), 1);
        let mut actual = vec![0; 1024];
        actual[16..18].copy_from_slice(&[0xd503201f, 0xd4000001]);
        actual[32..34].copy_from_slice(&[0x91000400, 0xd4000001]);
        actual[1023] = 0xdeadbeef; // 已撤销跨页块的最后一字不再属于快照。
        assert!(!pages[0].changed(Some(&actual)));
    }

    #[test]
    fn rebased_static_exit_can_publish_an_out_of_window_target() {
        let capacity = 1 << 20;
        let cache = ExecutableCache::new(capacity).unwrap();
        let mut emission = block::compile(
            GuestPc(0x10000),
            &[0x14000800], // b +8192,原位置的目标在逻辑窗口内。
            EntryContract::canonical(None),
            Geometry::for_capacity(capacity).unwrap(),
        )
        .unwrap();
        // 模拟同一发射物从磁盘缓存装载到窗口末页。
        emission.rebase(GuestPc(capacity - 4096));
        let execution = cache.execution();
        let block = execution.publish(emission, &TestSymbols).unwrap();
        assert_eq!(
            block.emission.exits[0].target,
            ExitTarget::Direct(GuestPc(capacity + 4096))
        );
        assert_eq!(cache.counts().0, 1);
        assert_eq!(
            execution.lookup(block.key()).unwrap().address(),
            block.address()
        );
    }

    #[test]
    fn failed_core_synchronization_never_publishes_an_entry() {
        struct RefusedSync;
        impl Symbols for RefusedSync {
            fn window_base(&self) -> u64 {
                0
            }
            fn address(&self, _: RuntimeSymbol) -> Option<HostAddress> {
                Some(HostAddress(0x1000))
            }
            fn synchronize_publication(&self) -> Result<(), std::io::Error> {
                Err(std::io::Error::other("执行核没有同步"))
            }
        }
        let capacity = 1 << 20;
        let cache = ExecutableCache::new(capacity).unwrap();
        let emission = block::compile(
            GuestPc(0x10000),
            &[0xd4000001],
            EntryContract::canonical(None),
            Geometry::for_capacity(capacity).unwrap(),
        )
        .unwrap();
        let key = BlockKey::new(emission.guest_pc, emission.entry.id);
        let execution = cache.execution();
        assert!(matches!(
            execution.publish(emission, &RefusedSync),
            Err(CacheError::Synchronization(_))
        ));
        assert!(execution.lookup(key).is_none());
        assert_eq!(
            cache.table(ContractId(0)).unwrap().lookup(GuestPc(key.pc)),
            None
        );
        assert_eq!(cache.counts().0, 0);
    }

    #[test]
    fn equal_hash_does_not_hide_changed_source_words() {
        let capacity = 1 << 20;
        let cache = ExecutableCache::new(capacity).unwrap();
        let geometry = Geometry::for_capacity(capacity).unwrap();
        let first = block::compile(GuestPc(0x10000), &[0xd2800020, 0xd4000001], EntryContract::canonical(None), geometry).unwrap();
        let mut changed = block::compile(GuestPc(0x10000), &[0xd2800040, 0xd4000001], EntryContract::canonical(None), geometry).unwrap();
        changed.source_hash = first.source_hash;
        let execution = cache.execution();
        execution.publish(first, &TestSymbols).unwrap();
        assert!(matches!(execution.publish(changed, &TestSymbols), Err(CacheError::Changed)));
    }

    #[test]
    fn raw_link_never_skips_a_required_source_check() {
        let capacity = 1 << 20;
        let cache = ExecutableCache::new(capacity).unwrap();
        let geometry = Geometry::for_capacity(capacity).unwrap();
        let execution = cache.execution();
        let target = block::compile_checked(GuestPc(0x10040), &[0xd4000001], EntryContract::canonical(None), geometry).unwrap();
        let target = execution.publish(target, &TestSymbols).unwrap();
        assert!(target.emission.source_check_resume.is_some());
        let source = block::compile(GuestPc(0x10000), &[0x14000010], EntryContract::canonical(None), geometry).unwrap();
        let source = execution.publish(source, &TestSymbols).unwrap();
        assert_eq!(source.unpolled, source.emission.instruction_budget);
        assert!(source.dependencies.contains(&target.key()));
    }
}
