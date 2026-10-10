//! 发布期链接、前驱撤销和静止期回收。执行闸仅跨原生边界获取,
//! 不在基本块热路径加锁。
//!
//! 直接出口有两种链接时机:发布时目标已存在,则在代码可见前直接写入 B;
//! 目标尚未发布,出口先经入口槽转移,并登记为待链接,目标发布后把出口首字
//! 的 NOP 改为 B(延迟链接)。已发布代码只会发生这一种单字修改,延迟链接
//! 一律指向目标带轮询的完整入口,因此不改变"无轮询直连链无环"的约束。
//! 目标失效时,所有直连到它的前驱(两种时机)一并撤销。
#![forbid(unsafe_code)]

use super::{
    mem::{CodeArena, CodeLease, FaultIndex, MemoryError, ProtectedPages, PublishError},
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

/// 尚未链接的直接出口。按块 ID 核对来源,失效后复用同一入口键的新块
/// 不会被旧出口偏移误改。
struct PendingExit {
    source: BlockKey,
    id: u64,
    offset: u32,
}

struct Published {
    next_id: u64,
    blocks: BTreeMap<BlockKey, Arc<Block>>,
    parents: BTreeMap<BlockKey, BTreeSet<BlockKey>>,
    raw_links: u64,
    slot_links: u64,
    late_links: u64,
    sources: BTreeMap<u64, Arc<SourcePage>>,
    /// 目标入口 → 等它发布的出口。
    pending: BTreeMap<BlockKey, Vec<PendingExit>>,
    /// 来源块 ID → 它登记过的目标,来源失效时撤销登记。
    pending_targets: BTreeMap<u64, Vec<BlockKey>>,
    /// 来源 → 延迟链接到的目标,来源失效时从目标的前驱集合中移除。
    late_children: BTreeMap<BlockKey, Vec<BlockKey>>,
}

struct Publication {
    emission: Emission,
    table: Arc<JumpTable>,
    offset: usize,
    relocations: Vec<(u32, Option<u64>, RelocationKind)>,
    dependencies: Vec<BlockKey>,
    unlinked: Vec<(BlockKey, u32)>,
    unpolled: u32,
    raw_links: u64,
    slot_links: u64,
}

/// 仅保留页到已发布块的所有权索引，用于范围失效；不保存扫描快照。
#[derive(Clone)]
struct SourcePage {
    owners: BTreeMap<BlockKey, Arc<Emission>>,
}
impl SourcePage {
    fn new(_: u64) -> Self {
        Self {
            owners: BTreeMap::new(),
        }
    }
    fn insert(&mut self, emission: Arc<Emission>) {
        self.owners.insert(
            BlockKey::new(emission.guest_pc, emission.entry.id),
            emission,
        );
    }
    fn remove(&mut self, key: BlockKey) -> bool {
        self.owners.remove(&key);
        self.owners.is_empty()
    }
}
impl Published {
    fn insert_source(&mut self, emission: &Arc<Emission>) {
        let end = emission.guest_pc.0 + u64::from(emission.source_bytes);
        for pc in (emission.guest_pc.0 & !4095..end).step_by(4096) {
            let page = self
                .sources
                .entry(pc)
                .or_insert_with(|| Arc::new(SourcePage::new(pc)));
            Arc::make_mut(page).insert(Arc::clone(emission));
        }
    }
    fn remove_source(&mut self, emission: &Emission) {
        let key = BlockKey::new(emission.guest_pc, emission.entry.id);
        let end = emission.guest_pc.0 + u64::from(emission.source_bytes);
        for pc in (emission.guest_pc.0 & !4095..end).step_by(4096) {
            if self
                .sources
                .get_mut(&pc)
                .is_some_and(|page| Arc::make_mut(page).remove(key))
            {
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
                late_links: 0,
                sources: BTreeMap::new(),
                pending: BTreeMap::new(),
                pending_targets: BTreeMap::new(),
                late_children: BTreeMap::new(),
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
    pub fn protected(&self) -> &ProtectedPages {
        &self.protected
    }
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
    /// (已发布块, 发布时直连, 经入口槽的出口, 延迟直连)
    pub fn counts(&self) -> (usize, u64, u64, u64) {
        let published = self.published.lock().expect("代码登记表损坏");
        (
            published.blocks.len(),
            published.raw_links,
            published.slot_links,
            published.late_links,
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
        self.cache
            .published
            .lock()
            .expect("代码登记表损坏")
            .blocks
            .values()
            .cloned()
            .collect()
    }
    pub fn publish(
        &self,
        emission: Emission,
        symbols: &impl Symbols,
    ) -> Result<Arc<Block>, CacheError> {
        self.publish_batch(vec![emission], symbols)
            .map(|mut blocks| blocks.remove(0))
    }
    pub fn publish_batch(
        &self,
        emissions: Vec<Emission>,
        symbols: &impl Symbols,
    ) -> Result<Vec<Arc<Block>>, CacheError> {
        if emissions.len() > 64 {
            return Err(CacheError::Metadata("代码发布批次过大"));
        }
        let mut published = self.cache.published.lock().expect("代码发布器损坏");
        let mut seen = BTreeSet::new();
        let mut output = Vec::with_capacity(emissions.len());
        let mut plans = Vec::new();
        let mut words = Vec::new();
        for emission in emissions {
            emission.validate().map_err(CacheError::Metadata)?;
            let key = BlockKey::new(emission.guest_pc, emission.entry.id);
            if !seen.insert(key) {
                return Err(CacheError::Metadata("发布批次中的入口重复"));
            }
            if let Some(existing) = published.blocks.get(&key) {
                if existing.emission.source_words != emission.source_words {
                    return Err(CacheError::Changed);
                }
                output.push(Some(Arc::clone(existing)));
                continue;
            }
            output.push(None);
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
            while words.len() % 4 != 0 {
                words.push(0xd503201f);
            }
            let offset = words.len() * 4;
            words.extend_from_slice(&emission.code);
            if words.len() * 4 > 1 << 20 {
                return Err(CacheError::Metadata("代码发布批次超过 1MiB"));
            }
            let unpolled = emission.instruction_budget;
            plans.push(Publication {
                emission,
                table,
                offset,
                relocations,
                dependencies: Vec::new(),
                unlinked: Vec::new(),
                unpolled,
                raw_links: 0,
                slot_links: 0,
            });
        }
        if plans.is_empty() {
            return Ok(output.into_iter().map(Option::unwrap).collect());
        }
        // Batch destinations become eligible only after earlier plans are fixed,
        // preserving the original acyclic direct-link / bounded polling rule.
        let mut staged: BTreeMap<BlockKey, (HostAddress, u32, u32, bool)> = BTreeMap::new();
        let result = self
            .cache
            .memory
            .publish(&words, |base, code| -> Result<(), CacheError> {
                for plan in &mut plans {
                    let emission = &plan.emission;
                    let own_work = emission.instruction_budget;
                    let base = HostAddress(base.0 + plan.offset as u64);
                    let code = &mut code[plan.offset / 4..plan.offset / 4 + emission.code.len()];
                    for (offset, value, kind) in &plan.relocations {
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
                        let destination = staged.get(&target_key).copied().or_else(|| {
                            published.blocks.get(&target_key).map(|block| {
                                (
                                    block.address(),
                                    block.emission.body_offset,
                                    block.unpolled,
                                    block.emission.source_check_resume.is_some(),
                                )
                            })
                        });
                        let Some((destination, body_offset, work, checked)) = destination else {
                            plan.slot_links += 1;
                            plan.unlinked.push((target_key, exit.offset));
                            continue;
                        };
                        // 目标只来自更早的发布,因此无轮询直连图不可能构成环。
                        let skip_poll =
                            !checked && own_work.saturating_add(work) <= MAX_UNPOLLED_INSTRUCTIONS;
                        let address =
                            destination.0 + if skip_poll { u64::from(body_offset) } else { 0 };
                        let current = base.0 + u64::from(exit.offset);
                        let delta = i128::from(address) - i128::from(current);
                        if delta & 3 != 0 || !(-(1i128 << 27)..(1i128 << 27)).contains(&delta) {
                            plan.slot_links += 1;
                            continue;
                        }
                        let index = exit.offset as usize / 4;
                        if index + 5 > code.len() || code[index] != 0xd503201f {
                            return Err(CacheError::Metadata("直连出口不完整"));
                        }
                        code[index] = 0x14000000 | ((delta / 4) as u32 & 0x03ffffff);
                        plan.dependencies.push(target_key);
                        plan.raw_links += 1;
                        if skip_poll {
                            plan.unpolled = plan.unpolled.max(own_work + work);
                        }
                    }
                    staged.insert(
                        BlockKey::new(emission.guest_pc, emission.entry.id),
                        (
                            base,
                            emission.body_offset,
                            plan.unpolled,
                            emission.source_check_resume.is_some(),
                        ),
                    );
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
        let mut ready = Vec::with_capacity(plans.len());
        for plan in plans {
            let key = BlockKey::new(plan.emission.guest_pc, plan.emission.entry.id);
            let code = code.slice(plan.offset, plan.emission.code.len() * 4)?;
            let id = BlockId(published.next_id);
            published.next_id += 1;
            let emission = Arc::new(plan.emission);
            self.cache
                .faults
                .publish(Arc::clone(&emission), code.clone());
            let block = Arc::new(Block {
                id,
                emission,
                code,
                unpolled: plan.unpolled,
                dependencies: plan.dependencies,
            });
            for dependency in &block.dependencies {
                published
                    .parents
                    .entry(*dependency)
                    .or_default()
                    .insert(key);
            }
            published.raw_links += plan.raw_links;
            published.slot_links += plan.slot_links;
            for (target, offset) in plan.unlinked {
                published
                    .pending
                    .entry(target)
                    .or_default()
                    .push(PendingExit {
                        source: key,
                        id: block.id.0,
                        offset,
                    });
                published
                    .pending_targets
                    .entry(block.id.0)
                    .or_default()
                    .push(target);
            }
            published.insert_source(&block.emission);
            published.blocks.insert(key, Arc::clone(&block));
            ready.push((key, block, plan.table));
        }
        // Every fault recipe is visible before any entry can reach batch code.
        for (key, block, table) in &ready {
            table
                .publish(GuestPc(key.pc), None, block.address())
                .map_err(|_| CacheError::Metadata("入口重复发布"))?;
        }
        // 新代码已跨核同步且故障索引可见,才把等待它的出口改为直接 B。
        for (key, block, _) in &ready {
            if block.emission.source_check_resume.is_none() {
                Self::link_pending(&mut published, *key, block);
            }
        }
        let mut ready = ready.into_iter();
        Ok(output
            .into_iter()
            .map(|block| block.unwrap_or_else(|| ready.next().unwrap().1))
            .collect())
    }
}

impl Execution<'_> {
    fn link_pending(published: &mut Published, key: BlockKey, target: &Block) {
        let Some(waiting) = published.pending.remove(&key) else {
            return;
        };
        for exit in waiting {
            if let Some(targets) = published.pending_targets.get_mut(&exit.id) {
                targets.retain(|pending| *pending != key);
                if targets.is_empty() {
                    published.pending_targets.remove(&exit.id);
                }
            }
            let Some(source) = published.blocks.get(&exit.source) else {
                continue;
            };
            if source.id.0 != exit.id {
                continue;
            }
            let current = source.address().0 + u64::from(exit.offset);
            let delta = i128::from(target.address().0) - i128::from(current);
            if delta & 3 != 0 || !(-(1i128 << 27)..(1i128 << 27)).contains(&delta) {
                continue;
            }
            let word = 0x1400_0000 | ((delta / 4) as u32 & 0x03ff_ffff);
            if source.code.patch_branch(exit.offset as usize, word) {
                published
                    .parents
                    .entry(key)
                    .or_default()
                    .insert(exit.source);
                published
                    .late_children
                    .entry(exit.source)
                    .or_default()
                    .push(key);
                published.late_links += 1;
            }
        }
    }
}

impl Mutation<'_> {
    pub fn invalidate(&self, start: GuestPc, length: u64) -> usize {
        if length == 0 {
            return 0;
        }
        let end = start.0.saturating_add(length);
        let mut published = self.cache.published.lock().expect("代码登记表损坏");
        let mut dead: BTreeSet<BlockKey> = published
            .sources
            .range(start.0 & !4095..end)
            .flat_map(|(_, page)| page.owners.iter())
            .filter(|(key, block)| key.pc < end && key.pc + u64::from(block.source_bytes) > start.0)
            .map(|(key, _)| *key)
            .collect();
        // 数据映射没有撤销任何入口,不清除 task 的跳转提示或重建故障索引。
        if dead.is_empty() {
            return 0;
        }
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
                let late = published.late_children.remove(key).unwrap_or_default();
                for child in block.dependencies.iter().chain(&late) {
                    if let Some(parents) = published.parents.get_mut(child) {
                        parents.remove(key);
                    }
                }
                published.parents.remove(key);
                for target in published
                    .pending_targets
                    .remove(&block.id.0)
                    .unwrap_or_default()
                {
                    if let Some(waiting) = published.pending.get_mut(&target) {
                        waiting.retain(|exit| exit.id != block.id.0);
                        if waiting.is_empty() {
                            published.pending.remove(&target);
                        }
                    }
                }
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
    fn indexed_invalidation_keeps_unrelated_entries_and_covers_cross_page_source() {
        let capacity = 1 << 20;
        let cache = ExecutableCache::new(capacity).unwrap();
        let geometry = Geometry::for_capacity(capacity).unwrap();
        let execution = cache.execution();
        let crossing = execution
            .publish(
                block::compile(
                    GuestPc(0x10ff8),
                    &[0xd503201f, 0xd503201f, 0xd4000001],
                    EntryContract::canonical(None),
                    geometry,
                )
                .unwrap(),
                &TestSymbols,
            )
            .unwrap();
        let nearby = execution
            .publish(
                block::compile(
                    GuestPc(0x11040),
                    &[0xd4000001],
                    EntryContract::canonical(None),
                    geometry,
                )
                .unwrap(),
                &TestSymbols,
            )
            .unwrap();
        let generation = cache.generation();
        let crossing_key = crossing.key();
        let nearby_key = nearby.key();
        drop(execution);
        let mutation = cache.mutation();
        assert_eq!(mutation.invalidate(GuestPc(0x80000), 4096), 0);
        assert_eq!(mutation.invalidate(GuestPc(0x11000), 0), 0);
        assert_eq!(mutation.invalidate(GuestPc(0x11008), 4), 0);
        assert_eq!(cache.generation(), generation);
        assert_eq!(mutation.invalidate(GuestPc(0x11000), 4), 1);
        assert_eq!(cache.generation(), generation + 1);
        drop(mutation);
        let execution = cache.execution();
        assert!(execution.lookup(crossing_key).is_none());
        assert!(execution.lookup(nearby_key).is_some());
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
        let first = block::compile(
            GuestPc(0x10000),
            &[0xd2800020, 0xd4000001],
            EntryContract::canonical(None),
            geometry,
        )
        .unwrap();
        let mut changed = block::compile(
            GuestPc(0x10000),
            &[0xd2800040, 0xd4000001],
            EntryContract::canonical(None),
            geometry,
        )
        .unwrap();
        changed.source_hash = first.source_hash;
        let execution = cache.execution();
        execution.publish(first, &TestSymbols).unwrap();
        assert!(matches!(
            execution.publish(changed, &TestSymbols),
            Err(CacheError::Changed)
        ));
    }

    #[test]
    fn raw_link_never_skips_a_required_source_check() {
        let capacity = 1 << 20;
        let cache = ExecutableCache::new(capacity).unwrap();
        let geometry = Geometry::for_capacity(capacity).unwrap();
        let execution = cache.execution();
        let target = block::compile_checked(
            GuestPc(0x10040),
            &[0xd4000001],
            EntryContract::canonical(None),
            geometry,
        )
        .unwrap();
        let target = execution.publish(target, &TestSymbols).unwrap();
        assert!(target.emission.source_check_resume.is_some());
        let source = block::compile(
            GuestPc(0x10000),
            &[0x14000010],
            EntryContract::canonical(None),
            geometry,
        )
        .unwrap();
        let source = execution.publish(source, &TestSymbols).unwrap();
        assert_eq!(source.unpolled, source.emission.instruction_budget);
        assert!(source.dependencies.contains(&target.key()));
    }

    #[test]
    fn batch_shares_code_publication_and_preserves_dependency_retirement() {
        struct CountSync(std::sync::atomic::AtomicUsize);
        impl Symbols for CountSync {
            fn window_base(&self) -> u64 {
                0
            }
            fn address(&self, _: RuntimeSymbol) -> Option<HostAddress> {
                Some(HostAddress(0x1000))
            }
            fn synchronize_publication(&self) -> Result<(), std::io::Error> {
                self.0.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
        }
        let symbols = CountSync(std::sync::atomic::AtomicUsize::new(0));
        let capacity = 1 << 20;
        let cache = ExecutableCache::new(capacity).unwrap();
        let geometry = Geometry::for_capacity(capacity).unwrap();
        let target = block::compile(
            GuestPc(0x10040),
            &[0xf9400020, 0xd4000001],
            EntryContract::canonical(None),
            geometry,
        )
        .unwrap();
        let source = block::compile(
            GuestPc(0x10000),
            &[0xf9400042, 0x1400000f],
            EntryContract::canonical(None),
            geometry,
        )
        .unwrap();
        let execution = cache.execution();
        let blocks = execution
            .publish_batch(vec![target, source], &symbols)
            .unwrap();
        assert_eq!(symbols.0.load(Ordering::Relaxed), 1);
        assert!(blocks[1].address().0 > blocks[0].address().0);
        assert!(blocks[1].address().0 - blocks[0].address().0 < 4096);
        assert!(blocks[1].dependencies.contains(&blocks[0].key()));
        for b in &blocks {
            assert_eq!(execution.lookup(b.key()).unwrap().address(), b.address());
            assert_eq!(
                cache
                    .table(b.emission.entry.id)
                    .unwrap()
                    .lookup(b.emission.guest_pc),
                Some(b.address())
            );
            let pc = HostAddress(b.address().0 + b.emission.fault_recipes[0].start as u64);
            assert!(cache.faults.lookup(pc).is_some());
        }
        drop(execution);
        assert_eq!(cache.mutation().invalidate(GuestPc(0x10040), 8), 2);
        assert_eq!(cache.counts().0, 0);
    }

    #[test]
    fn failed_batch_sync_and_duplicate_input_expose_no_entries() {
        struct Refused;
        impl Symbols for Refused {
            fn window_base(&self) -> u64 {
                0
            }
            fn address(&self, _: RuntimeSymbol) -> Option<HostAddress> {
                Some(HostAddress(0x1000))
            }
            fn synchronize_publication(&self) -> Result<(), std::io::Error> {
                Err(std::io::Error::other("refused"))
            }
        }
        let capacity = 1 << 20;
        let cache = ExecutableCache::new(capacity).unwrap();
        let geometry = Geometry::for_capacity(capacity).unwrap();
        let a = block::compile(
            GuestPc(0x10000),
            &[0xd4000001],
            EntryContract::canonical(None),
            geometry,
        )
        .unwrap();
        let b = block::compile(
            GuestPc(0x10040),
            &[0xd4000001],
            EntryContract::canonical(None),
            geometry,
        )
        .unwrap();
        let execution = cache.execution();
        assert!(matches!(
            execution.publish_batch(vec![a.clone(), b], &Refused),
            Err(CacheError::Synchronization(_))
        ));
        assert!(matches!(
            execution.publish_batch(vec![a.clone(), a], &TestSymbols),
            Err(CacheError::Metadata(_))
        ));
        assert_eq!(cache.counts().0, 0);
        assert!(
            cache
                .table(ContractId(0))
                .unwrap()
                .lookup(GuestPc(0x10000))
                .is_none()
        );
        assert!(
            cache
                .table(ContractId(0))
                .unwrap()
                .lookup(GuestPc(0x10040))
                .is_none()
        );
    }
}
