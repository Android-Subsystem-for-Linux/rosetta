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
    translate::{
        CodeTier, Constant, ContractId, Emission, ExitTarget, RelocationKind, RuntimeSymbol,
    },
};
#[cfg(any(target_os = "android", test))]
use std::sync::{OnceLock, atomic::AtomicU8};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard,
        atomic::{AtomicU64, Ordering},
    },
};

/// 跳过轮询的链同时限制静态客体指令总数,不只限制块数。
const MAX_UNPOLLED_INSTRUCTIONS: u32 = 1024;
/// 每个执行线程最多 256 个统计页,每页 128 个单元。
pub const PROFILE_CAPACITY: u32 = 32_768;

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
impl BlockId {
    pub fn get(self) -> u64 {
        self.0
    }
}

pub struct Block {
    pub id: BlockId,
    /// Mutation 退役时回收;旧 Arc 可以继续存活,新版本以 BlockId 区分统计。
    pub profile_index: Option<u32>,
    pub emission: Arc<Emission>,
    code: CodeLease,
    unpolled: u32,
    dependencies: Vec<BlockKey>,
    #[cfg(any(target_os = "android", test))]
    profiling_eligible: OnceLock<bool>,
    #[cfg(any(target_os = "android", test))]
    source_checks: AtomicU8,
}
impl Block {
    pub fn address(&self) -> HostAddress {
        self.code.address()
    }
    pub fn key(&self) -> BlockKey {
        BlockKey::new(self.emission.guest_pc, self.emission.entry.id)
    }
    /// 同一发布版本的源码快照不可变,检查入口不能反复解码它。
    #[cfg(any(target_os = "android", test))]
    pub fn profiling_eligible(&self) -> bool {
        *self.profiling_eligible.get_or_init(|| {
            crate::translate::block::DecodedBlock::new(
                self.emission.guest_pc,
                &self.emission.source_words,
            )
            .profiling_eligible()
        })
    }
    /// 只决定何时尝试重新保护,不证明源码未变。每版本最多尝试一次。
    #[cfg(any(target_os = "android", test))]
    pub fn record_source_check(&self) -> bool {
        self.emission.source_check_resume.is_some()
            && self
                .source_checks
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                    (count < 64).then(|| count + 1)
                })
                .is_ok_and(|count| count == 63)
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
    #[error("采样候选索引预算耗尽")]
    ProfileCapacity,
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
    next_profile: u32,
    free_profiles: Vec<u32>,
    blocks: BTreeMap<BlockKey, Arc<Block>>,
    identities: BTreeMap<u64, BlockKey>,
    parents: BTreeMap<BlockKey, BTreeSet<BlockKey>>,
    raw_links: u64,
    slot_links: u64,
    late_links: u64,
    #[cfg(feature = "probe")]
    total_published: u64,
    #[cfg(feature = "probe")]
    total_retired: u64,
    sources: BTreeMap<u64, Arc<SourcePage>>,
    /// 目标入口 → 等它发布的出口。
    pending: BTreeMap<BlockKey, Vec<PendingExit>>,
    /// 来源块 ID → 它登记过的目标,来源失效时撤销登记。
    pending_targets: BTreeMap<u64, Vec<BlockKey>>,
    /// 来源 → 延迟链接到的目标,来源失效时从目标的前驱集合中移除。
    late_children: BTreeMap<BlockKey, Vec<BlockKey>>,
}

struct Publication {
    id: BlockId,
    profile_index: Option<u32>,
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
    fn source_pages(emission: &Emission) -> impl Iterator<Item = u64> {
        emission.source_ranges().flat_map(|(pc, words, _)| {
            let last = (u128::from(pc.0) + words.len() as u128 * 4 - 1) as u64 & !4095;
            (pc.0 & !4095..=last).step_by(4096)
        })
    }
    fn insert_source(&mut self, emission: &Arc<Emission>) {
        for pc in Self::source_pages(emission) {
            let page = self
                .sources
                .entry(pc)
                .or_insert_with(|| Arc::new(SourcePage::new(pc)));
            Arc::make_mut(page).insert(Arc::clone(emission));
        }
    }
    fn remove_source(&mut self, emission: &Emission) {
        let key = BlockKey::new(emission.guest_pc, emission.entry.id);
        for pc in Self::source_pages(emission) {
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
                next_profile: 0,
                free_profiles: Vec::new(),
                blocks: BTreeMap::new(),
                identities: BTreeMap::new(),
                parents: BTreeMap::new(),
                raw_links: 0,
                slot_links: 0,
                late_links: 0,
                #[cfg(feature = "probe")]
                total_published: 0,
                #[cfg(feature = "probe")]
                total_retired: 0,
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
    /// 不可变源码使用者的快照。运行时在 Memory 临界区内与最终发布
    /// 串行化;仅有这个快照本身不证明没有尚未发布的候选。
    pub fn source_owners(&self, start: GuestPc, length: u64) -> Vec<Arc<Emission>> {
        let end = (u128::from(start.0) + u128::from(length)).min(1u128 << 64);
        let published = self.published.lock().expect("代码登记表损坏");
        let mut owners: Vec<_> = published
            .sources
            .range(start.0 & !4095..)
            .take_while(|(page, _)| u128::from(**page) < end)
            .flat_map(|(_, page)| page.owners.iter())
            .filter(|(_, emission)| emission.source_overlaps(start, length))
            .collect();
        owners.sort_unstable_by_key(|(key, _)| **key);
        owners.dedup_by_key(|(key, _)| **key);
        owners
            .into_iter()
            .map(|(_, emission)| Arc::clone(emission))
            .collect()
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
    /// 探针中的累计发布和实际退役块数,不进入产品热路径。
    #[cfg(feature = "probe")]
    pub fn probe_lifetime_counts(&self) -> (u64, u64) {
        let published = self.published.lock().expect("代码登记表损坏");
        (published.total_published, published.total_retired)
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
    pub fn lookup_id(&self, id: u64) -> Option<Arc<Block>> {
        let published = self.cache.published.lock().expect("代码登记表损坏");
        published
            .identities
            .get(&id)
            .and_then(|key| published.blocks.get(key))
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
        // 计划暂借索引,全部可失败的发布步骤完成后才正式占用。失败不会
        // 消耗索引;单调 BlockId 则允许留空,从不重新使用旧版本的身份。
        let free_profiles: Vec<_> = published
            .free_profiles
            .iter()
            .rev()
            .copied()
            .take(emissions.len())
            .collect();
        let mut profiles = free_profiles
            .into_iter()
            .chain(published.next_profile..PROFILE_CAPACITY);
        let mut seen = BTreeSet::new();
        let mut output = Vec::with_capacity(emissions.len());
        let mut plans = Vec::new();
        let mut words = Vec::new();
        for emission in emissions {
            emission.validate().map_err(CacheError::Metadata)?;
            if emission.guest_pc.0 >= self.cache.capacity {
                return Err(CacheError::Metadata("块入口超出逻辑窗口"));
            }
            let key = BlockKey::new(emission.guest_pc, emission.entry.id);
            if !seen.insert(key) {
                return Err(CacheError::Metadata("发布批次中的入口重复"));
            }
            if let Some(existing) = published.blocks.get(&key) {
                if existing.emission.tier != emission.tier
                    || existing.emission.preferred_target != emission.preferred_target
                    || existing.emission.source_words != emission.source_words
                    || existing.emission.additional_sources != emission.additional_sources
                    || existing.emission.source_check_resume.is_some()
                        != emission.source_check_resume.is_some()
                {
                    return Err(CacheError::Changed);
                }
                output.push(Some(Arc::clone(existing)));
                continue;
            }
            output.push(None);
            let table = self.cache.table(emission.entry.id)?;
            let id = BlockId(published.next_id);
            published.next_id = published
                .next_id
                .checked_add(1)
                .ok_or(CacheError::Metadata("代码块身份耗尽"))?;
            let profile_index = if emission.tier == CodeTier::Plain {
                None
            } else {
                Some(profiles.next().ok_or(CacheError::ProfileCapacity)?)
            };
            let mut relocations = Vec::new();
            for relocation in &emission.relocations {
                let value = match relocation.kind {
                    RelocationKind::Const(Constant::Scalar(value)) => value,
                    RelocationKind::Const(Constant::BlockIdentity) => id.get(),
                    RelocationKind::Const(Constant::ProfileIndex) => u64::from(
                        profile_index.ok_or(CacheError::Metadata("普通块不能引用采样索引"))?,
                    ),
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
                id,
                profile_index,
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
        // 批内目标只有在之前的计划固定后才可被直连,保持直连无环、
        // 轮询有界的规则。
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
                        // 尚在计数的块只固定入口槽地址,不绑定另一个版本的
                        // native 地址。目标升级不会因此重置本块的采样。
                        if emission.tier == CodeTier::Profiling {
                            plan.slot_links += 1;
                            continue;
                        }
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
            let emission = Arc::new(plan.emission);
            self.cache
                .faults
                .publish(Arc::clone(&emission), code.clone());
            let block = Arc::new(Block {
                id: plan.id,
                profile_index: plan.profile_index,
                emission,
                code,
                unpolled: plan.unpolled,
                dependencies: plan.dependencies,
                #[cfg(any(target_os = "android", test))]
                profiling_eligible: OnceLock::new(),
                #[cfg(any(target_os = "android", test))]
                source_checks: AtomicU8::new(0),
            });
            if let Some(index) = block.profile_index {
                if published.free_profiles.last().copied() == Some(index) {
                    published.free_profiles.pop();
                } else {
                    debug_assert_eq!(index, published.next_profile);
                    published.next_profile += 1;
                }
            }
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
            published.identities.insert(block.id.get(), key);
            published.blocks.insert(key, Arc::clone(&block));
            #[cfg(feature = "probe")]
            {
                published.total_published += 1;
            }
            ready.push((key, block, plan.table));
        }
        // 任何入口能到达批内代码之前,全部故障现场已经可见。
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
            if source.emission.tier == CodeTier::Profiling {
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
    pub fn lookup(&self, key: BlockKey) -> Option<Arc<Block>> {
        self.cache
            .published
            .lock()
            .expect("代码登记表损坏")
            .blocks
            .get(&key)
            .cloned()
    }

    /// 只撤销指定原生版本及直接依赖其地址的前驱。内联了相同源码的
    /// 独立区域不依赖该地址,不因优化选型变化而丢失。
    pub fn retire(&self, key: BlockKey, expected: BlockId) -> usize {
        let mut published = self.cache.published.lock().expect("代码登记表损坏");
        if published
            .blocks
            .get(&key)
            .is_none_or(|block| block.id != expected)
        {
            return 0;
        }
        self.retire_blocks(&mut published, BTreeSet::from([key]))
    }

    pub fn invalidate(&self, start: GuestPc, length: u64) -> usize {
        if length == 0 {
            return 0;
        }
        let end = (u128::from(start.0) + u128::from(length)).min(1u128 << 64);
        let mut published = self.cache.published.lock().expect("代码登记表损坏");
        let dead: BTreeSet<BlockKey> = published
            .sources
            .range(start.0 & !4095..)
            .take_while(|(page, _)| u128::from(**page) < end)
            .flat_map(|(_, page)| page.owners.iter())
            .filter(|(_, block)| block.source_overlaps(start, length))
            .map(|(key, _)| *key)
            .collect();
        self.retire_blocks(&mut published, dead)
    }

    fn retire_blocks(&self, published: &mut Published, mut dead: BTreeSet<BlockKey>) -> usize {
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
        let mut native_ranges = BTreeMap::new();
        for key in &dead {
            if let Some(block) = published.blocks.remove(key) {
                published.identities.remove(&block.id.get());
                if let Some(index) = block.profile_index {
                    published.free_profiles.push(index);
                }
                published.remove_source(&block.emission);
                self.cache
                    .table(ContractId(key.contract))
                    .expect("已发布块有跳转表")
                    .invalidate(GuestPc(key.pc));
                native_ranges.insert(block.address().0, block.code.length() as u64);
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
        self.cache.faults.retire(&native_ranges);
        #[cfg(feature = "probe")]
        {
            published.total_retired += native_ranges.len() as u64;
        }
        self.cache.generation.fetch_add(1, Ordering::Release);
        dead.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        arena::table::Geometry,
        translate::{CodeTier, EntryContract, SourceRange, block},
    };

    #[test]
    fn profiling_eligibility_follows_source_versions_while_old_handles_survive() {
        let cache = ExecutableCache::new(1 << 20).unwrap();
        let geometry = Geometry::for_capacity(1 << 20).unwrap();
        let compile = |word| {
            block::compile(
                GuestPc(0x10000),
                &[word],
                EntryContract::canonical(None),
                geometry,
            )
            .unwrap()
        };
        let old = cache
            .execution()
            .publish(compile(0x94000004), &TestSymbols)
            .unwrap();
        assert!(old.profiling_eligible());
        assert!(Arc::ptr_eq(
            &cache.execution().lookup_id(old.id.get()).unwrap(),
            &old,
        ));
        assert_eq!(cache.mutation().retire(old.key(), old.id), 1);
        assert!(cache.execution().lookup_id(old.id.get()).is_none());
        let current = cache
            .execution()
            .publish(compile(0xd65f03c0), &TestSymbols)
            .unwrap();
        assert_ne!(old.id, current.id);
        assert!(cache.execution().lookup_id(old.id.get()).is_none());
        assert!(Arc::ptr_eq(
            &cache.execution().lookup_id(current.id.get()).unwrap(),
            &current,
        ));
        assert!(!current.profiling_eligible());
        assert!(old.profiling_eligible());
    }

    #[test]
    fn source_reprotection_is_requested_once_per_checked_version_across_threads() {
        let cache = ExecutableCache::new(1 << 20).unwrap();
        let emission = block::compile_checked(
            GuestPc(0x10000),
            &[0xd65f03c0],
            EntryContract::canonical(None),
            Geometry::for_capacity(1 << 20).unwrap(),
        )
        .unwrap();
        let old = cache
            .execution()
            .publish(emission.clone(), &TestSymbols)
            .unwrap();
        let attempts = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..8)
                .map(|_| scope.spawn(|| (0..128).filter(|_| old.record_source_check()).count()))
                .collect();
            workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .sum::<usize>()
        });
        assert_eq!(attempts, 1);
        assert_eq!(cache.mutation().retire(old.key(), old.id), 1);
        let current = cache.execution().publish(emission, &TestSymbols).unwrap();
        assert!((0..63).all(|_| !current.record_source_check()));
        assert!(current.record_source_check());
        assert!(!old.record_source_check());
    }

    struct TestSymbols;
    impl TestSymbols {
        fn candidate(pc: u64) -> Emission {
            let mut emission = block::compile(
                GuestPc(pc),
                &[0xf9400020, 0xd4000001],
                EntryContract::canonical(None),
                Geometry::for_capacity(1 << 20).unwrap(),
            )
            .unwrap();
            emission.tier = CodeTier::Profiling;
            if !emission.code.len().is_multiple_of(2) {
                emission.code.push(0xd503201f);
            }
            emission.relocations.push(crate::translate::Relocation {
                offset: emission.code.len() as u32 * 4,
                kind: RelocationKind::Const(Constant::ProfileIndex),
            });
            emission.code.extend([0, 0]);
            emission
        }
    }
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
        let owners = cache.source_owners(GuestPc(0x10ff8), 4096);
        assert_eq!(owners.len(), 2);
        assert!(Arc::ptr_eq(&owners[0], &crossing.emission));
        assert!(Arc::ptr_eq(&owners[1], &nearby.emission));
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
    fn version_retirement_preserves_inline_copies_until_source_changes() {
        let cache = ExecutableCache::new(1 << 20).unwrap();
        let geometry = Geometry::for_capacity(1 << 20).unwrap();
        let callee = [0xf9400020, 0xd65f03c0];
        let sources = [
            SourceRange::new(GuestPc(0x10004), vec![0xd4000001]),
            SourceRange::new(GuestPc(0x20000), callee.to_vec()),
        ];
        let block::RegionCompilation::Ready(region) = block::compile_region(
            GuestPc(0x10000),
            &[0x94004000], // bl 0x20000
            &sources,
            crate::translate::block::RegionGoal::Trace(Some(GuestPc(0x20000))),
            EntryContract::canonical(None),
            geometry,
            false,
        )
        .unwrap() else {
            panic!("真实内联区域未形成")
        };
        let execution = cache.execution();
        let region = execution.publish(*region, &TestSymbols).unwrap();
        let predecessor = execution
            .publish(
                block::compile(
                    GuestPc(0x30000),
                    &[0x17ff8000], // b 0x10000
                    EntryContract::canonical(None),
                    geometry,
                )
                .unwrap(),
                &TestSymbols,
            )
            .unwrap();
        let mut separate = block::compile(
            GuestPc(0x20000),
            &callee,
            EntryContract::canonical(None),
            geometry,
        )
        .unwrap();
        separate.tier = CodeTier::Profiling;
        let separate = execution.publish(separate, &TestSymbols).unwrap();
        assert!(predecessor.dependencies.contains(&region.key()));
        assert!(!region.dependencies.contains(&separate.key()));
        let region_fault =
            HostAddress(region.address().0 + u64::from(region.emission.fault_recipes[0].start));
        let generation = cache.generation();
        drop(execution);
        assert_eq!(cache.mutation().retire(separate.key(), separate.id), 1);
        assert_eq!(cache.generation(), generation + 1);
        let execution = cache.execution();
        assert_eq!(execution.lookup(region.key()).unwrap().id, region.id);
        assert_eq!(
            execution.lookup(predecessor.key()).unwrap().id,
            predecessor.id
        );
        assert!(cache.faults.lookup(region_fault).is_some());
        assert!(execution.lookup(separate.key()).is_none());
        let replacement = execution
            .publish(separate.emission.as_ref().clone(), &TestSymbols)
            .unwrap();
        assert_eq!(replacement.profile_index, separate.profile_index);
        assert_ne!(replacement.id, separate.id);
        drop(execution);
        assert_eq!(cache.mutation().retire(separate.key(), separate.id), 0);
        assert_eq!(cache.generation(), generation + 1);
        assert_eq!(cache.mutation().invalidate(GuestPc(0x20000), 8), 3);
        assert!(cache.faults.lookup(region_fault).is_none());
        assert_eq!(cache.counts().0, 0);
    }

    #[test]
    fn profiling_exits_keep_slots_without_native_dependencies_or_pending_links() {
        let cache = ExecutableCache::new(1 << 20).unwrap();
        let geometry = Geometry::for_capacity(1 << 20).unwrap();
        let execution = cache.execution();
        let first_target = execution
            .publish(TestSymbols::candidate(0x10000), &TestSymbols)
            .unwrap();
        let mut source = block::compile(
            GuestPc(0x10040),
            &[0x17fffff0], // b 0x10000
            EntryContract::canonical(None),
            geometry,
        )
        .unwrap();
        source.tier = CodeTier::Profiling;
        let source = execution.publish(source, &TestSymbols).unwrap();
        let mut waiting = block::compile(
            GuestPc(0x20000),
            &[0x14001000], // b 0x24000,尚未发布。
            EntryContract::canonical(None),
            geometry,
        )
        .unwrap();
        waiting.tier = CodeTier::Profiling;
        let waiting = execution.publish(waiting, &TestSymbols).unwrap();
        execution
            .publish(TestSymbols::candidate(0x24000), &TestSymbols)
            .unwrap();
        assert!(source.dependencies.is_empty());
        assert!(waiting.dependencies.is_empty());
        let published = cache.published.lock().unwrap();
        assert!(!published.pending_targets.contains_key(&source.id.get()));
        assert!(!published.pending_targets.contains_key(&waiting.id.get()));
        assert!(!published.late_children.contains_key(&source.key()));
        assert!(!published.late_children.contains_key(&waiting.key()));
        drop(published);
        drop(execution);
        assert_eq!(
            cache.mutation().retire(first_target.key(), first_target.id),
            1
        );
        let execution = cache.execution();
        assert_eq!(execution.lookup(source.key()).unwrap().id, source.id);
        assert_eq!(execution.lookup(waiting.key()).unwrap().id, waiting.id);
    }

    #[test]
    fn precise_retirement_covers_native_ancestors_but_preserves_other_contracts_and_waiters() {
        let cache = ExecutableCache::new(1 << 20).unwrap();
        let geometry = Geometry::for_capacity(1 << 20).unwrap();
        let execution = cache.execution();
        let target = execution
            .publish(TestSymbols::candidate(0x10000), &TestSymbols)
            .unwrap();
        let other_contract = execution
            .publish(
                block::compile(
                    GuestPc(0x10000),
                    &target.emission.source_words,
                    EntryContract::canonical(Some(crate::isa::Base::Sp)),
                    geometry,
                )
                .unwrap(),
                &TestSymbols,
            )
            .unwrap();
        let middle = execution
            .publish(
                block::compile(
                    GuestPc(0x30000),
                    &[0x54f00000], // b.eq 0x10000; fallthrough 0x30004尚未发布。
                    EntryContract::canonical(None),
                    geometry,
                )
                .unwrap(),
                &TestSymbols,
            )
            .unwrap();
        let ancestor = execution
            .publish(
                block::compile(
                    GuestPc(0x40000),
                    &[0x17ffc000], // b 0x30000
                    EntryContract::canonical(None),
                    geometry,
                )
                .unwrap(),
                &TestSymbols,
            )
            .unwrap();
        let waiter = execution
            .publish(
                block::compile(
                    GuestPc(0x50000),
                    &[0x14004000], // b 0x60000
                    EntryContract::canonical(None),
                    geometry,
                )
                .unwrap(),
                &TestSymbols,
            )
            .unwrap();
        assert!(middle.dependencies.contains(&target.key()));
        assert!(ancestor.dependencies.contains(&middle.key()));
        assert!(
            cache
                .published
                .lock()
                .unwrap()
                .pending_targets
                .contains_key(&middle.id.get())
        );
        drop(execution);
        assert_eq!(cache.mutation().retire(target.key(), target.id), 3);
        let execution = cache.execution();
        assert!(execution.lookup(target.key()).is_none());
        assert!(execution.lookup(middle.key()).is_none());
        assert!(execution.lookup(ancestor.key()).is_none());
        assert_eq!(
            execution.lookup(other_contract.key()).unwrap().id,
            other_contract.id
        );
        assert_eq!(execution.lookup(waiter.key()).unwrap().id, waiter.id);
        let published = cache.published.lock().unwrap();
        assert!(!published.pending_targets.contains_key(&middle.id.get()));
        assert!(!published.parents.contains_key(&target.key()));
        assert!(!published.parents.contains_key(&middle.key()));
        assert!(published.pending_targets.contains_key(&waiter.id.get()));
        assert!(
            published
                .pending
                .values()
                .flatten()
                .all(|exit| exit.id != middle.id.get())
        );
    }

    #[test]
    fn profile_indices_cover_more_than_one_page_and_reuse_only_retired_versions() {
        let cache = ExecutableCache::new(1 << 20).unwrap();
        let execution = cache.execution();
        let mut blocks = Vec::new();
        for batch in 0..4 {
            blocks.extend(
                execution
                    .publish_batch(
                        (0..64)
                            .map(|index| {
                                TestSymbols::candidate(0x10000 + (batch * 64 + index) * 16)
                            })
                            .collect(),
                        &TestSymbols,
                    )
                    .unwrap(),
            );
        }
        let indices: BTreeSet<_> = blocks.iter().map(|block| block.profile_index).collect();
        assert_eq!(indices.len(), 256);
        assert_eq!(blocks[0].profile_index, Some(0));
        assert_eq!(blocks[255].profile_index, Some(255));
        let retained = Arc::clone(&blocks[129]);
        let fault_pc =
            HostAddress(retained.address().0 + u64::from(retained.emission.fault_recipes[0].start));
        let fault = cache.faults.lookup(fault_pc).unwrap();
        drop(execution);
        assert_eq!(cache.mutation().retire(retained.key(), retained.id), 1);
        assert_eq!(fault.guest_pc, retained.emission.guest_pc);
        assert!(cache.faults.lookup(fault_pc).is_none());
        let execution = cache.execution();
        let replacement = execution
            .publish(retained.emission.as_ref().clone(), &TestSymbols)
            .unwrap();
        assert_eq!(replacement.profile_index, retained.profile_index);
        assert_ne!(replacement.id, retained.id);
        assert!(execution.lookup_id(retained.id.get()).is_none());
        // 旧 Arc 和信号借用仍存活,也不会阻止已退役索引复用或释放新块。
        drop(execution);
        assert_eq!(cache.mutation().retire(retained.key(), retained.id), 0);
        assert_eq!(
            cache.mutation().retire(replacement.key(), replacement.id),
            1
        );
        drop(fault);
        drop(retained);
    }

    #[test]
    fn profile_index_budget_and_failed_publications_do_not_consume_indices() {
        struct Refused;
        impl Symbols for Refused {
            fn window_base(&self) -> u64 {
                0
            }
            fn address(&self, _: RuntimeSymbol) -> Option<HostAddress> {
                Some(HostAddress(0x1000))
            }
            fn synchronize_publication(&self) -> Result<(), std::io::Error> {
                Err(std::io::Error::other("发布同步失败"))
            }
        }
        let cache = ExecutableCache::new(1 << 20).unwrap();
        // 单独检查分配器的最后一个名额,无需发布三万多个无关代码块。
        cache.published.lock().unwrap().next_profile = PROFILE_CAPACITY - 1;
        let execution = cache.execution();
        let first = TestSymbols::candidate(0x10000);
        let second = TestSymbols::candidate(0x10040);
        assert!(matches!(
            execution.publish_batch(vec![first.clone(), second], &TestSymbols),
            Err(CacheError::ProfileCapacity)
        ));
        assert!(matches!(
            execution.publish(first.clone(), &Refused),
            Err(CacheError::Synchronization(_))
        ));
        assert!(matches!(
            execution.publish_batch(vec![first.clone(), first.clone()], &TestSymbols),
            Err(CacheError::Metadata(_))
        ));
        let mut cancelled = first.clone();
        cancelled.relocations[0].kind = RelocationKind::Cancel;
        assert!(matches!(
            execution.publish(cancelled, &TestSymbols),
            Err(CacheError::Cancelled)
        ));
        assert_eq!(cache.counts().0, 0);
        let published = cache.published.lock().unwrap();
        assert_eq!(published.next_profile, PROFILE_CAPACITY - 1);
        assert!(published.free_profiles.is_empty());
        drop(published);
        let candidate = execution.publish(first, &TestSymbols).unwrap();
        assert_eq!(candidate.profile_index, Some(PROFILE_CAPACITY - 1));
        let mut plain = TestSymbols::candidate(0x10080);
        plain.tier = CodeTier::Plain;
        plain
            .relocations
            .retain(|relocation| relocation.kind != RelocationKind::Const(Constant::ProfileIndex));
        assert_eq!(
            execution
                .publish(plain, &TestSymbols)
                .unwrap()
                .profile_index,
            None
        );
        assert_eq!(
            execution
                .publish(candidate.emission.as_ref().clone(), &TestSymbols)
                .unwrap()
                .id,
            candidate.id
        );
        drop(execution);
        assert_eq!(cache.mutation().retire(candidate.key(), candidate.id), 1);
        let execution = cache.execution();
        let replacement = execution
            .publish(TestSymbols::candidate(0x10000), &TestSymbols)
            .unwrap();
        assert_eq!(replacement.profile_index, candidate.profile_index);
        assert_ne!(replacement.id, candidate.id);
    }

    #[test]
    fn auxiliary_sources_invalidate_the_region_and_its_linked_predecessor_only() {
        let capacity = 1 << 20;
        let cache = ExecutableCache::new(capacity).unwrap();
        let geometry = Geometry::for_capacity(capacity).unwrap();
        let mut region = block::compile(
            GuestPc(0x10000),
            &[0xd4000001],
            EntryContract::canonical(None),
            geometry,
        )
        .unwrap();
        region.tier = CodeTier::Region;
        region.additional_sources = vec![
            SourceRange::new(GuestPc(0x10080), vec![0xd503201f]),
            SourceRange::new(GuestPc(0x40ffc), vec![0xd503201f; 2]),
        ];
        region.instruction_budget = region.source_word_count() as u32;
        let execution = cache.execution();
        let region = execution.publish(region, &TestSymbols).unwrap();
        let predecessor = execution
            .publish(
                block::compile(
                    GuestPc(0x10040),
                    &[0x17fffff0], // b 0x10000
                    EntryContract::canonical(None),
                    geometry,
                )
                .unwrap(),
                &TestSymbols,
            )
            .unwrap();
        assert!(predecessor.dependencies.contains(&region.key()));
        let unrelated = execution
            .publish(
                block::compile(
                    GuestPc(0x41040),
                    &[0xd4000001],
                    EntryContract::canonical(None),
                    geometry,
                )
                .unwrap(),
                &TestSymbols,
            )
            .unwrap();
        drop(execution);
        let mutation = cache.mutation();
        assert_eq!(mutation.invalidate(GuestPc(0x20000), 4096), 0);
        assert_eq!(mutation.invalidate(GuestPc(0x41008), 4), 0);
        assert_eq!(mutation.invalidate(GuestPc(0x41000), 4), 2);
        drop(mutation);
        let execution = cache.execution();
        assert!(execution.lookup(region.key()).is_none());
        assert!(execution.lookup(predecessor.key()).is_none());
        assert!(execution.lookup(unrelated.key()).is_some());
        let pages = &cache.published.lock().unwrap().sources;
        assert!(!pages.contains_key(&0x10000));
        assert!(!pages.contains_key(&0x40000));
        assert_eq!(pages.len(), 1);
    }

    #[test]
    fn final_address_space_word_is_indexed_and_retired_without_overflow() {
        let capacity = 1 << 20;
        let cache = ExecutableCache::new(capacity).unwrap();
        let mut emission = block::compile(
            GuestPc(0x10000),
            &[0xd4000001],
            EntryContract::canonical(None),
            Geometry::for_capacity(capacity).unwrap(),
        )
        .unwrap();
        emission.tier = CodeTier::Region;
        emission.additional_sources =
            vec![SourceRange::new(GuestPc(u64::MAX - 3), vec![0xd503201f])];
        emission.instruction_budget = 2;
        let execution = cache.execution();
        execution.publish(emission, &TestSymbols).unwrap();
        drop(execution);
        assert_eq!(cache.mutation().invalidate(GuestPc(u64::MAX - 3), 4), 1);
        assert!(cache.published.lock().unwrap().sources.is_empty());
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
    fn failed_publication_exposes_no_entry_or_reusable_block_identity() {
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
            execution.publish(emission.clone(), &RefusedSync),
            Err(CacheError::Synchronization(_))
        ));
        assert!(execution.lookup(key).is_none());
        assert_eq!(
            cache.table(ContractId(0)).unwrap().lookup(GuestPc(key.pc)),
            None
        );
        assert_eq!(cache.counts().0, 0);
        let first = execution.publish(emission.clone(), &TestSymbols).unwrap();
        assert!(first.id.get() > 1);
        drop(execution);
        assert_eq!(cache.mutation().invalidate(GuestPc(key.pc), 4), 1);
        let execution = cache.execution();
        let replacement = execution.publish(emission, &TestSymbols).unwrap();
        assert!(replacement.id.get() > first.id.get());
        assert!(execution.lookup_id(first.id.get()).is_none());
        assert_eq!(
            execution.lookup_id(replacement.id.get()).unwrap().key(),
            key
        );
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
    fn publication_reuse_requires_all_sources_and_the_same_tier() {
        let capacity = 1 << 20;
        let cache = ExecutableCache::new(capacity).unwrap();
        let mut first = block::compile(
            GuestPc(0x10000),
            &[0xd4000001],
            EntryContract::canonical(None),
            Geometry::for_capacity(capacity).unwrap(),
        )
        .unwrap();
        first.tier = CodeTier::Region;
        first.additional_sources = vec![SourceRange::new(GuestPc(0x20000), vec![0xd503201f])];
        first.instruction_budget = 2;
        let mut changed = first.clone();
        changed.additional_sources[0].words[0] ^= 1;
        let mut changed_tier = first.clone();
        changed_tier.tier = CodeTier::Plain;
        let mut changed_target = first.clone();
        changed_target.preferred_target = Some(GuestPc(0x20000));
        let execution = cache.execution();
        let published = execution.publish(first.clone(), &TestSymbols).unwrap();
        assert_eq!(
            execution.publish(first, &TestSymbols).unwrap().id,
            published.id
        );
        assert_eq!(
            execution.lookup_id(published.id.get()).unwrap().key(),
            published.key()
        );
        assert!(execution.lookup_id(published.id.get() + 1).is_none());
        for emission in [changed, changed_tier, changed_target] {
            assert!(matches!(
                execution.publish(emission, &TestSymbols),
                Err(CacheError::Changed)
            ));
        }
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
