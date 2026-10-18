//! 一个执行进程的原生引擎。Binder 只用于一次性引导和按需创建线程;
//! 执行线程取用和归还 task 仍使用上游 sysmsg 队列。
#![forbid(unsafe_code)]

use super::{
    asm::{self, Boundary},
    bootstrap::{Bootstrap, Ready},
    cache::CacheRuntime,
    control,
    memory::{FetchError, Memory},
    signal, sys,
};
use crate::{
    abi::{
        GuestPc, HostAddress, ThreadHandle,
        engine::EngineTlb,
        shm::{Context, FAULT, Queue, Region, SYSCALL, SyscallMessage, ThreadMessage},
    },
    arena::{
        lifecycle::{Block, BlockId, BlockKey, ExecutableCache, Execution, Mutation, Symbols},
        table::Geometry,
    },
    isa::{Action, Base, Branch, Reg},
    translate::{
        CodeTier, Emission, EntryContract, RuntimeSymbol, SourceRange,
        block::{self, CompileError},
    },
};
use prost::Message;
use std::{
    collections::{BTreeMap, BTreeSet},
    os::fd::OwnedFd,
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
};

const MAX_BLOCK_WORDS: usize = 256;
const MAX_REGION_WORDS: usize = 4096;
const HWCAP_DIT: u64 = 1 << 24;

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Read,
        os::{fd::IntoRawFd, unix::net::UnixStream},
    };

    impl Optimization {
        fn fixture(pc: u64, dependencies: Vec<SourceRange>) -> Self {
            Self {
                origin: OptimizationOrigin::Callee,
                source: Arc::new(
                    block::compile(
                        GuestPc(pc),
                        &[0xd65f03c0],
                        EntryContract::canonical(None),
                        Geometry::for_capacity(1 << 40).unwrap(),
                    )
                    .unwrap(),
                ),
                dependencies,
                preferred: None,
                selected: CodeTier::Plain,
                attempts: 1,
            }
        }
    }

    #[test]
    fn source_index_keeps_same_page_neighbors_and_invalidates_negative_dependencies() {
        let mut plans = Optimizations::default();
        let first = BlockKey::new(GuestPc(0x10000), crate::translate::ContractId(0));
        let neighbor = BlockKey::new(GuestPc(0x10020), crate::translate::ContractId(0));
        let negative = BlockKey::new(GuestPc(0x20000), crate::translate::ContractId(0));
        plans.insert(first, Optimization::fixture(first.pc, Vec::new()));
        plans.insert(neighbor, Optimization::fixture(neighbor.pc, Vec::new()));
        plans.insert(
            negative,
            Optimization::fixture(
                negative.pc,
                vec![SourceRange::new(GuestPc(0x5004), vec![0xd4000001])],
            ),
        );
        plans.forget(0x10001, 1);
        assert!(plans.get(&first).is_none());
        assert!(plans.get(&neighbor).is_some());
        assert!(plans.get(&negative).is_some());
        plans.forget(0x5004, 4);
        assert!(plans.get(&negative).is_none());
        assert!(!plans.pages.contains_key(&0x5000));
        plans.forget(0x10020, 4);
        assert!(plans.entries.is_empty());
        assert!(plans.pages.is_empty());
    }

    #[test]
    fn replacing_and_updating_decisions_removes_old_source_index_entries() {
        let mut plans = Optimizations::default();
        let key = BlockKey::new(GuestPc(0x10000), crate::translate::ContractId(0));
        for dependency in [0x5000, 0x6000] {
            plans.insert(
                key,
                Optimization::fixture(
                    key.pc,
                    vec![SourceRange::new(GuestPc(dependency), vec![0xd4000001])],
                ),
            );
        }
        plans.forget(0x5000, 4);
        assert!(plans.get(&key).is_some());
        plans
            .update(&key, |plan| {
                plan.dependencies = vec![SourceRange::new(GuestPc(0x7000), Vec::new())];
            })
            .unwrap();
        plans.forget(0x6000, 4);
        assert!(plans.get(&key).is_some());
        // 空快照仍是失败候选的定位点,映射覆盖它时须重新选型。
        plans.forget(0x6fff, 2);
        assert!(plans.entries.is_empty());
        assert!(plans.pages.is_empty());
    }

    #[test]
    fn publishing_a_region_reindexes_its_inline_sources() {
        let mut plans = Optimizations::default();
        let key = BlockKey::new(GuestPc(0x10000), crate::translate::ContractId(0));
        plans.insert(
            key,
            Optimization::fixture(
                key.pc,
                vec![SourceRange::new(GuestPc(0x5000), vec![0xd4000001])],
            ),
        );
        let block::RegionCompilation::Ready(region) = block::compile_region(
            GuestPc(key.pc),
            &[0xd61f0120],
            &[SourceRange::new(GuestPc(0x40000), vec![0xd4000001])],
            block::RegionGoal::Trace(Some(GuestPc(0x40000))),
            EntryContract::canonical(None),
            Geometry::for_capacity(1 << 40).unwrap(),
            false,
        )
        .unwrap() else {
            panic!("区域未生成")
        };
        plans
            .update(&key, |plan| {
                plan.source = Arc::new(*region);
                plan.dependencies.clear();
                plan.selected = CodeTier::Region;
            })
            .unwrap();
        plans.forget(0x5000, 4);
        assert!(plans.get(&key).is_some());
        plans.forget(0x40000, 4);
        assert!(plans.entries.is_empty());
        assert!(plans.pages.is_empty());
    }

    #[test]
    fn indexed_invalidation_matches_existing_overlap_rules_at_boundaries() {
        let ranges = [
            (0x5000, 0),
            (0x5001, 0),
            (0x4fff, 6),
            (0x5ffe, 8),
            (u64::MAX - 1, 1),
            (0, u64::MAX),
        ];
        for (start, length) in ranges {
            let mut plans = Optimizations::default();
            for (index, (pc, words)) in [
                (0x5000, vec![0xd4000001]),
                (0x5002, Vec::new()),
                (0x5ffc, vec![0xd503201f; 4]),
                (u64::MAX - 3, vec![0xd65f03c0]),
            ]
            .into_iter()
            .enumerate()
            {
                let key = BlockKey::new(
                    GuestPc(0x10000 + index as u64 * 0x1000),
                    crate::translate::ContractId(0),
                );
                plans.insert(
                    key,
                    Optimization::fixture(key.pc, vec![SourceRange::new(GuestPc(pc), words)]),
                );
            }
            let expected: BTreeSet<_> = plans
                .entries
                .iter()
                .filter(|(_, plan)| !plan.overlaps(start, length))
                .map(|(key, _)| *key)
                .collect();
            plans.forget(start, length);
            assert_eq!(
                plans.entries.keys().copied().collect::<BTreeSet<_>>(),
                expected
            );
        }
    }

    #[test]
    fn region_selection_keeps_current_target_and_rejects_stale_cached_tiers() {
        let pc = GuestPc(0x10000);
        let sources = [
            SourceRange::new(GuestPc(0x11000), vec![0xd4000001]),
            SourceRange::new(GuestPc(0x12000), vec![0xd4000001]),
        ];
        let compile = |target| {
            let block::RegionCompilation::Ready(emission) = block::compile_region(
                pc,
                &[0xd61f0120],
                &sources,
                block::RegionGoal::Trace(Some(GuestPc(target))),
                EntryContract::canonical(None),
                Geometry::for_capacity(1 << 40).unwrap(),
                false,
            )
            .unwrap() else {
                panic!("区域未生成")
            };
            Arc::new(*emission)
        };
        let old = compile(0x11000);
        let current = compile(0x12000);
        let mut plan = Optimization {
            origin: OptimizationOrigin::Exit,
            source: Arc::clone(&old),
            dependencies: Vec::new(),
            preferred: Some(GuestPc(0x12000)),
            selected: CodeTier::Region,
            attempts: 2,
        };
        assert!(!plan.accepts(&old));
        assert!(plan.accepts(&current));
        let plain = block::compile(
            pc,
            &[0xd61f0120],
            EntryContract::canonical(None),
            Geometry::for_capacity(1 << 40).unwrap(),
        )
        .unwrap();
        assert!(!plan.accepts(&plain));
        plan.selected = CodeTier::Plain;
        assert!(plan.accepts(&plain));
        assert!(!plan.accepts(&current));
    }

    #[test]
    fn callee_evidence_requires_the_original_profiled_call() {
        let mut call = block::compile(
            GuestPc(0x10000),
            &[0x94000040],
            EntryContract::canonical(None),
            Geometry::for_capacity(1 << 40).unwrap(),
        )
        .unwrap();
        call.tier = CodeTier::Profiling;
        assert_eq!(
            Engine::sampled_callee(&call, GuestPc(0x10100), 64, 58),
            Some(GuestPc(0x10100))
        );
        call.tier = CodeTier::Region;
        assert_eq!(
            Engine::sampled_callee(&call, GuestPc(0x10100), 64, 64),
            None
        );
        call.tier = CodeTier::Profiling;
        call.source_words[0] = 0xd61f0120;
        assert_eq!(
            Engine::sampled_callee(&call, GuestPc(0x10100), 64, 64),
            None
        );
        call.source_words[0] = 0xd63f0120;
        assert_eq!(
            Engine::sampled_callee(&call, GuestPc(0x10100), 64, 57),
            None
        );
        assert_eq!(
            Engine::sampled_callee(&call, GuestPc(0x10101), 64, 64),
            None
        );
    }

    #[test]
    fn no_gain_terminal_selection_depends_on_examined_auxiliary_code() {
        let source = Arc::new(
            block::compile(
                GuestPc(0x10000),
                &[0xd65f03c0],
                EntryContract::canonical(None),
                Geometry::for_capacity(1 << 40).unwrap(),
            )
            .unwrap(),
        );
        let plan = Optimization {
            origin: OptimizationOrigin::Callee,
            source,
            dependencies: vec![SourceRange::new(GuestPc(0x20000), vec![0xd503201f])],
            preferred: None,
            selected: CodeTier::Plain,
            attempts: 1,
        };
        assert!(plan.overlaps(0x20000, 4));
        assert!(!plan.overlaps(0x20004, 4));
    }

    #[test]
    fn callee_terminals_reopen_only_after_their_decision_sources_change() {
        let source = Arc::new(
            block::compile(
                GuestPc(0x10000),
                &[0xd65f03c0],
                EntryContract::canonical(None),
                Geometry::for_capacity(1 << 40).unwrap(),
            )
            .unwrap(),
        );
        for attempts in [1, 2] {
            let mut plan = Optimization {
                origin: OptimizationOrigin::Callee,
                source: Arc::clone(&source),
                dependencies: vec![SourceRange::new(GuestPc(0x20000), vec![0xd503201f])],
                preferred: None,
                selected: CodeTier::Plain,
                attempts,
            };
            assert!(plan.accepts(&source));
            // 这个转换只由完整决策来源不匹配触发,预算重新可用不会调用。
            assert!(plan.reconsider_changed_dependencies());
            assert!(plan.selected == CodeTier::Region);
            assert_eq!(plan.attempts, 1);
            plan.origin = OptimizationOrigin::Exit;
            assert!(!plan.reconsider_changed_dependencies());
        }
    }

    #[test]
    fn callee_region_misses_never_create_an_unobservable_profiling_tier() {
        let choice =
            Engine::profile_selection(CodeTier::Region, OptimizationOrigin::Callee, 1, 0x20000, 64);
        assert!(choice.0 == CodeTier::Plain);
        assert_eq!(choice.1, 2);
        assert_eq!(choice.2, None);
        let choice =
            Engine::profile_selection(CodeTier::Region, OptimizationOrigin::Exit, 1, 0x20000, 64);
        assert!(choice.0 == CodeTier::Profiling);
        assert_eq!(choice.1, 1);
    }

    #[test]
    fn imported_region_origin_comes_from_the_original_control_transfer() {
        let pc = GuestPc(0x10000);
        let entry = EntryContract::canonical(None);
        let geometry = Geometry::for_capacity(1 << 40).unwrap();
        let ranges = [
            SourceRange::new(GuestPc(0x10004), vec![0x91000400, 0xd65f03c0]),
            SourceRange::new(GuestPc(0x10100), vec![0xd65f03c0]),
        ];
        let block::RegionCompilation::Ready(callee) = block::compile_region(
            pc,
            &[0xb4000800],
            &ranges,
            block::RegionGoal::Trace(None),
            entry,
            geometry,
            false,
        )
        .unwrap() else {
            panic!("callee 区域未生成")
        };
        assert!(OptimizationOrigin::from_emission(&callee) == OptimizationOrigin::Callee);
        let choice = Engine::profile_selection(
            callee.tier,
            OptimizationOrigin::from_emission(&callee),
            1,
            0x20000,
            64,
        );
        assert!(choice.0 == CodeTier::Plain);

        let ranges = [
            SourceRange::new(GuestPc(0x10004), vec![0xd4000001]),
            SourceRange::new(GuestPc(0x10100), vec![0x91000400, 0xd65f03c0]),
        ];
        let block::RegionCompilation::Ready(exit) = block::compile_region(
            pc,
            &[0x94000040],
            &ranges,
            block::RegionGoal::Trace(None),
            entry,
            geometry,
            false,
        )
        .unwrap() else {
            panic!("调用点区域未生成")
        };
        assert!(OptimizationOrigin::from_emission(&exit) == OptimizationOrigin::Exit);
        assert_eq!(callee.preferred_target, exit.preferred_target);
    }

    #[test]
    fn static_loop_selection_does_not_discard_a_cached_callee_trace() {
        let pc = GuestPc(0x10000);
        let entry = EntryContract::canonical(None);
        let geometry = Geometry::for_capacity(1 << 40).unwrap();
        let words = [0xd4000001, 0xf1000421, 0x54ffffc1, 0xaa0103e0, 0xd4000001];
        let source = block::DecodedBlock::new(GuestPc(pc.0 + 4), &words[1..]);
        let plain = source.compile(entry, geometry, false).unwrap();
        assert!(Engine::needs_selection(&source, &plain));
        let block::RegionCompilation::Ready(trace) = block::compile_region(
            GuestPc(pc.0 + 4),
            source.words(),
            &[SourceRange::new(pc, words.to_vec())],
            block::RegionGoal::Trace(None),
            entry,
            geometry,
            false,
        )
        .unwrap() else {
            panic!("调用入口轨迹未生成");
        };
        assert!(!trace.root_loop);
        assert!(OptimizationOrigin::from_emission(&trace) == OptimizationOrigin::Callee);
        assert!(!Engine::needs_selection(&source, &trace));

        let words = [
            0xf8408410, 0x8b100231, 0xf1000421, 0xb4000061, 0x3607ff81, 0x17fffffb, 0xaa1103e0,
            0xd4000001,
        ];
        let source = block::DecodedBlock::new(GuestPc(pc.0 + 16), &words[4..]);
        let block::RegionCompilation::Ready(region) = block::compile_region(
            GuestPc(pc.0 + 16),
            source.words(),
            &[SourceRange::new(pc, words.to_vec())],
            block::RegionGoal::Loop,
            entry,
            geometry,
            false,
        )
        .unwrap() else {
            panic!("循环区域未生成");
        };
        assert!(region.root_loop);
        assert!(OptimizationOrigin::from_emission(&region) == OptimizationOrigin::Loop);
        assert!(!Engine::needs_selection(&source, &region));
    }

    #[test]
    fn invalid_bootstrap_messages_release_all_transferred_descriptors() {
        for bytes in [vec![0x80], Bootstrap::default().encode_to_vec()] {
            let (memory, mut memory_peer) = UnixStream::pair().unwrap();
            let (control, mut control_peer) = UnixStream::pair().unwrap();
            let (kill, mut kill_peer) = UnixStream::pair().unwrap();
            let result = Engine::attach_hosted(
                bytes,
                vec![
                    memory.into_raw_fd(),
                    control.into_raw_fd(),
                    kill.into_raw_fd(),
                ],
                0,
                "/invalid-bootstrap-test".into(),
            );
            assert!(matches!(
                result,
                Err(EngineError::Bootstrap(_)) | Err(EngineError::Configuration(_))
            ));
            assert_eq!(memory_peer.read(&mut [0]).unwrap(), 0);
            assert_eq!(control_peer.read(&mut [0]).unwrap(), 0);
            assert_eq!(kill_peer.read(&mut [0]).unwrap(), 0);
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("执行端配置: {0}")]
    Configuration(&'static str),
    #[error("执行端引导消息: {0}")]
    Bootstrap(#[from] prost::DecodeError),
    #[error("执行端 I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("执行端信号: {0}")]
    Signal(#[from] signal::SignalError),
    #[error("执行端缓存: {0}")]
    Cache(#[from] crate::arena::lifecycle::CacheError),
    #[error("执行端已经停止")]
    Stopped,
}

#[derive(Clone)]
struct Optimization {
    origin: OptimizationOrigin,
    source: Arc<Emission>,
    dependencies: Vec<SourceRange>,
    preferred: Option<GuestPc>,
    selected: CodeTier,
    attempts: u8,
}

/// 同一把锁维护选型及其全部源码依赖,包括未生成区域的决策来源。
#[derive(Default)]
struct Optimizations {
    entries: BTreeMap<BlockKey, Optimization>,
    pages: BTreeMap<u64, BTreeSet<BlockKey>>,
}

impl Optimizations {
    fn get(&self, key: &BlockKey) -> Option<&Optimization> {
        self.entries.get(key)
    }

    fn insert(&mut self, key: BlockKey, plan: Optimization) {
        self.remove(&key);
        for page in plan.pages() {
            self.pages.entry(page).or_default().insert(key);
        }
        self.entries.insert(key, plan);
    }

    fn remove(&mut self, key: &BlockKey) -> Option<Optimization> {
        let plan = self.entries.remove(key)?;
        for page in plan.pages() {
            self.remove_page(page, key);
        }
        Some(plan)
    }

    fn update<T>(
        &mut self,
        key: &BlockKey,
        update: impl FnOnce(&mut Optimization) -> T,
    ) -> Option<T> {
        let (before, after, result) = {
            let plan = self.entries.get_mut(key)?;
            let before = plan.pages();
            let result = update(plan);
            (before, plan.pages(), result)
        };
        for page in before.difference(&after) {
            self.remove_page(*page, key);
        }
        for page in after.difference(&before) {
            self.pages.entry(*page).or_default().insert(*key);
        }
        Some(result)
    }

    fn remove_page(&mut self, page: u64, key: &BlockKey) {
        let owners = self.pages.get_mut(&page).expect("选型源码页已登记");
        assert!(owners.remove(key), "选型源码使用者已登记");
        if owners.is_empty() {
            self.pages.remove(&page);
        }
    }

    fn forget(&mut self, start: u64, length: u64) {
        // 零长度仍枚举定位点所在页,最终沿用原有 overlaps 判定。
        let end = (u128::from(start) + u128::from(length.max(1))).min(1u128 << 64);
        let candidates: BTreeSet<_> = self
            .pages
            .range(start & !4095..)
            .take_while(|(page, _)| u128::from(**page) < end)
            .flat_map(|(_, owners)| owners.iter().copied())
            .collect();
        for key in candidates {
            if self
                .entries
                .get(&key)
                .expect("选型源码使用者存在")
                .overlaps(start, length)
            {
                self.remove(&key);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OptimizationOrigin {
    Exit,
    Callee,
    Loop,
}

impl OptimizationOrigin {
    fn from_emission(emission: &Emission) -> Self {
        // 根带采样出口的区域可重新采样；调用证据或静态循环形成的
        // 入口区域没有独立计数器，只在真实决策源码变化后重新选型。
        if emission.tier == CodeTier::Region
            && !block::DecodedBlock::new(emission.guest_pc, &emission.source_words)
                .profiling_eligible()
        {
            if emission.root_loop
                && emission.preferred_target.is_none()
                && block::DecodedBlock::new(emission.guest_pc, &emission.source_words)
                    .has_backward_condition()
            {
                Self::Loop
            } else {
                Self::Callee
            }
        } else {
            Self::Exit
        }
    }
}

enum RegionDecision {
    Region(Box<Emission>),
    NoRegion(Vec<SourceRange>),
}

enum BlockError {
    Fetch(FetchError),
    Reconsider(BlockKey, BlockId),
    Reprotect(BlockKey, BlockId),
}

impl From<FetchError> for BlockError {
    fn from(error: FetchError) -> Self {
        Self::Fetch(error)
    }
}

impl Optimization {
    fn goal(&self) -> block::RegionGoal {
        if self.origin == OptimizationOrigin::Loop {
            assert!(self.preferred.is_none());
            block::RegionGoal::Loop
        } else if self.origin == OptimizationOrigin::Callee && self.preferred.is_some() {
            block::RegionGoal::Return(self.preferred.unwrap())
        } else {
            block::RegionGoal::Trace(self.preferred)
        }
    }

    fn pages(&self) -> BTreeSet<u64> {
        let sources = self
            .source
            .source_ranges()
            .map(|(pc, words, _)| (pc, words.len()))
            .chain(
                self.dependencies
                    .iter()
                    .map(|source| (source.pc, source.words.len())),
            );
        let mut pages = BTreeSet::new();
        for (pc, words) in sources {
            // 空快照也保留定位点,让后续映射变化能撤销失败的候选。
            let end = (u128::from(pc.0) + (words as u128 * 4).max(1)).min(1u128 << 64);
            pages.extend(
                (u128::from(pc.0 & !4095)..end)
                    .step_by(4096)
                    .map(|page| page as u64),
            );
        }
        pages
    }

    fn matches_primary(&self, words: &[u32]) -> bool {
        words.starts_with(&self.source.source_words)
    }
    fn overlaps(&self, start: u64, length: u64) -> bool {
        let begin = u128::from(start);
        let end = begin + u128::from(length);
        self.source.source_overlaps(GuestPc(start), length)
            || self.dependencies.iter().any(|source| {
                (source.pc.0 as u128) < end
                    && source.pc.0 as u128 + source.words.len() as u128 * 4 > begin
            })
    }
    fn accepts(&self, emission: &Emission) -> bool {
        self.selected == emission.tier
            && (self.selected != CodeTier::Region
                || (self.preferred == emission.preferred_target
                    && (self.origin != OptimizationOrigin::Loop || emission.root_loop)))
    }
    fn reconsider_changed_dependencies(&mut self) -> bool {
        if self.origin == OptimizationOrigin::Exit {
            return false;
        }
        // 入口区域不伪造根出口样本；真实决策源码改变才重新尝试。
        self.selected = CodeTier::Region;
        if self.origin == OptimizationOrigin::Loop {
            self.preferred = None;
        }
        self.attempts = 1;
        true
    }
}

struct StartGate {
    started: Mutex<bool>,
    ready: Condvar,
}
struct ExecutorThread {
    gate: Arc<StartGate>,
    join: Option<JoinHandle<()>>,
}
pub struct Engine {
    config: Bootstrap,
    memory: Mutex<Memory>,
    window: sys::GuestWindow,
    cache: Arc<ExecutableCache>,
    control: Option<Arc<control::ControlRuntime>>,
    persistent: Option<CacheRuntime>,
    syscall: SyscallMessage,
    syscall_tid: AtomicI32,
    // Kept through stop: forced termination remains available during/after joins.
    _kill: Option<OwnedFd>,
    syscall_join: Mutex<Option<JoinHandle<()>>>,
    queue: OnceLock<Arc<Queue>>,
    threads: Mutex<BTreeMap<u32, ExecutorThread>>,
    stop: AtomicBool,
    stop_serial: Mutex<()>,
    // 先置 paused 再取得缓存写闸;新进入者先检查同一把锁。
    paused: Mutex<u32>,
    resume: Condvar,
    mutation: Mutex<()>,
    reported_faults: AtomicU64,
    optimizations: Mutex<Optimizations>,
    profile_pages: Arc<Mutex<usize>>,
    #[cfg(feature = "probe")]
    profile_page_limit: std::sync::atomic::AtomicUsize,
    #[cfg(feature = "probe")]
    preprepare_profile_pages: AtomicBool,
    #[cfg(feature = "probe")]
    syscall_resumes: AtomicU64,
    #[cfg(feature = "probe")]
    syscall_switches: AtomicU64,
    #[cfg(feature = "probe")]
    code_write_faults: AtomicU64,
    #[cfg(feature = "probe")]
    maintenance_requests: AtomicU64,
    #[cfg(feature = "probe")]
    pause_calls: AtomicU64,
}

impl Engine {
    #[cfg(feature = "probe")]
    pub fn attach(
        config: Bootstrap,
        fds: Vec<i32>,
        data_dir: Option<std::path::PathBuf>,
    ) -> Result<Arc<Self>, EngineError> {
        Self::attach_inner(|| Ok(config), fds, None, data_dir)
    }

    pub fn attach_hosted(
        config: Vec<u8>,
        fds: Vec<i32>,
        trusted_uid: u32,
        data_dir: std::path::PathBuf,
    ) -> Result<Arc<Self>, EngineError> {
        Self::attach_inner(
            || Ok(Bootstrap::decode(config.as_slice())?),
            fds,
            Some(trusted_uid),
            Some(data_dir),
        )
    }

    fn attach_inner(
        config: impl FnOnce() -> Result<Bootstrap, EngineError>,
        fds: Vec<i32>,
        trusted_uid: Option<u32>,
        data_dir: Option<std::path::PathBuf>,
    ) -> Result<Arc<Self>, EngineError> {
        #[cfg(target_os = "android")]
        android_logger::init_once(
            android_logger::Config::default()
                .with_tag("a64shim")
                .with_max_level(if cfg!(feature = "probe") {
                    log::LevelFilter::Trace
                } else {
                    log::LevelFilter::Info
                }),
        );
        // 先接收所有权,配置和重复初始化的失败路径也会自动关闭 FD。
        let mut owned = sys::take_fds(fds)?;
        if owned.len() != if trusted_uid.is_some() { 3 } else { 1 } {
            return Err(EngineError::Configuration(
                "需要 memoryFile、native D-Bus 与终止 pipe",
            ));
        }
        if data_dir.as_ref().is_some_and(|path| {
            !path.is_absolute() || path.as_os_str().as_encoded_bytes().contains(&0)
        }) {
            return Err(EngineError::Configuration(
                "dataDir 必须是无 NUL 的绝对路径",
            ));
        }
        let config = config()?;
        config.validate().map_err(EngineError::Configuration)?;
        let kill = trusted_uid
            .map(|_| sys::SignalPipe::bind_kill(owned.pop().expect("kill FD")))
            .transpose()?;
        let control_fd = trusted_uid.map(|_| owned.pop().expect("控制 FD"));
        let file = Arc::new(owned.pop().expect("memoryFile FD"));
        let mappings = Arc::new(super::files::Table::seeded(
            config.memory_file_id as u64,
            config.memory_descriptor_id,
            Arc::clone(&file),
        )?);
        let control = trusted_uid
            .map(|uid| {
                control::ControlRuntime::start(
                    control_fd.expect("控制 FD"),
                    uid,
                    Arc::clone(&mappings),
                )
            })
            .transpose()?
            .map(Arc::new);
        let window =
            sys::reserve_window().ok_or(EngineError::Configuration("没有连续 guest 地址窗口"))?;
        if window.capacity < config.minimum_capacity {
            return Err(EngineError::Configuration("窗口小于该实例的逻辑容量承诺"));
        }
        signal::install()?;
        let message = Region::map_file(&*file, config.syscall_file_offset, 8192, true)
            .map_err(std::io::Error::from)?;
        let syscall = SyscallMessage::new(message).map_err(EngineError::Configuration)?;
        let memory = Memory::new(config, window, mappings)?;
        let cache = Arc::new(ExecutableCache::new(window.capacity)?);
        let persistent = data_dir.and_then(|directory| {
            match CacheRuntime::start(directory, window.capacity, config.hwcap1, config.hwcap2) {
                Ok(cache) => Some(cache),
                Err(error) => {
                    log::warn!("后台缓存不可用: {error}");
                    None
                }
            }
        });
        let engine = Arc::new(Self {
            config,
            memory: Mutex::new(memory),
            window,
            cache,
            control,
            persistent,
            syscall,
            syscall_tid: AtomicI32::new(0),
            _kill: kill,
            syscall_join: Mutex::new(None),
            queue: OnceLock::new(),
            threads: Mutex::new(BTreeMap::new()),
            stop: AtomicBool::new(false),
            stop_serial: Mutex::new(()),
            paused: Mutex::new(0),
            resume: Condvar::new(),
            mutation: Mutex::new(()),
            reported_faults: AtomicU64::new(0),
            optimizations: Mutex::new(Optimizations::default()),
            profile_pages: Arc::new(Mutex::new(0)),
            #[cfg(feature = "probe")]
            profile_page_limit: std::sync::atomic::AtomicUsize::new(
                crate::abi::engine::PROFILE_TOTAL_PAGES,
            ),
            #[cfg(feature = "probe")]
            preprepare_profile_pages: AtomicBool::new(true),
            #[cfg(feature = "probe")]
            syscall_resumes: AtomicU64::new(0),
            #[cfg(feature = "probe")]
            syscall_switches: AtomicU64::new(0),
            #[cfg(feature = "probe")]
            code_write_faults: AtomicU64::new(0),
            #[cfg(feature = "probe")]
            maintenance_requests: AtomicU64::new(0),
            #[cfg(feature = "probe")]
            pause_calls: AtomicU64::new(0),
        });
        let (ready, reply) = mpsc::sync_channel(1);
        let service = Arc::clone(&engine);
        let join = thread::Builder::new()
            .name("a64-syscall".into())
            .spawn(move || {
                service
                    .syscall_tid
                    .store(sys::native_tid(), Ordering::Release);
                if ready.send(()).is_err() {
                    return;
                }
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| service.syscall_loop()))
                    .is_err()
                {
                    sys::fatal("syscall 服务线程发生 panic");
                }
            });
        let join = match join {
            Ok(join) => join,
            Err(error) => {
                engine.stop();
                return Err(error.into());
            }
        };
        *engine.syscall_join.lock().expect("syscall 线程表损坏") = Some(join);
        reply.recv().map_err(|_| EngineError::Stopped)?;
        Ok(engine)
    }

    #[cfg(feature = "probe")]
    pub fn probe_window(&self) -> (HostAddress, u64) {
        (self.window.base, self.window.capacity)
    }
    #[cfg(feature = "probe")]
    pub fn probe_file_count(&self) -> usize {
        self.memory.lock().expect("映射簿损坏").file_count()
    }
    #[cfg(feature = "probe")]
    pub fn probe_in_guest(&self, id: u32) -> bool {
        signal::guest_running(&self.cache, id)
    }
    #[cfg(feature = "probe")]
    pub fn probe_signal_synchronization(&self) -> Result<(), std::io::Error> {
        signal::probe_signal_synchronization(&self.cache)
    }
    #[cfg(feature = "probe")]
    pub fn probe_publication_mode(&self) -> &'static str {
        signal::publication_mode()
    }
    #[cfg(feature = "probe")]
    pub fn probe_syscall_paths(&self) -> (u64, u64) {
        (
            self.syscall_resumes.load(Ordering::Relaxed),
            self.syscall_switches.load(Ordering::Relaxed),
        )
    }
    /// (IC/ISB 请求, 暂停调用, 累计退役块, 累计新发布块)。
    /// 预热后的发布增量用于核对同一输入的重译次数。
    #[cfg(feature = "probe")]
    pub fn probe_jit_counts(&self) -> (u64, u64, u64, u64) {
        let (published, retired) = self.cache.probe_lifetime_counts();
        (
            self.maintenance_requests.load(Ordering::Acquire),
            self.pause_calls.load(Ordering::Acquire),
            retired,
            published,
        )
    }
    #[cfg(feature = "probe")]
    pub fn probe_code_protection(&self, address: u64) -> (bool, u64) {
        (
            self.cache.protected().contains(address),
            self.code_write_faults.load(Ordering::Acquire),
        )
    }
    #[cfg(feature = "probe")]
    pub fn probe_source_word_count(&self, pc: u64) -> Option<usize> {
        self.cache
            .execution()
            .lookup(BlockKey::new(GuestPc(pc), crate::translate::ContractId(0)))
            .map(|block| block.emission.source_word_count())
    }

    #[cfg(feature = "probe")]
    pub fn probe_emission(&self, pc: u64) -> Option<Arc<Emission>> {
        self.cache
            .execution()
            .lookup(BlockKey::new(GuestPc(pc), crate::translate::ContractId(0)))
            .map(|block| Arc::clone(&block.emission))
    }

    /// 包含全部入口契约；Arc保留代码租约，诊断读取期间不会复用该代码段。
    #[cfg(feature = "probe")]
    pub fn probe_blocks(&self) -> Vec<Arc<Block>> {
        self.cache.execution().blocks()
    }

    #[cfg(feature = "probe")]
    pub fn probe_cache_imports(&self) -> u64 {
        self.persistent.as_ref().map_or(0, CacheRuntime::imports)
    }
    #[cfg(feature = "probe")]
    pub fn probe_cached_entry(&self, pc: GuestPc) -> bool {
        self.cache
            .execution()
            .lookup(BlockKey::new(pc, EntryContract::canonical(None).id))
            .is_some()
    }

    /// (已发布块, 发布时直连, 经入口槽的出口, 延迟直连)
    #[cfg(feature = "probe")]
    pub fn probe_link_counts(&self) -> (usize, u64, u64, u64) {
        self.cache.counts()
    }
    #[cfg(feature = "probe")]
    pub fn probe_publication(
        &self,
        emissions: Vec<crate::translate::Emission>,
        batch: bool,
        before_publish: impl FnOnce() -> Result<(), String>,
    ) -> Result<u64, String> {
        let execution = self.cache.execution();
        let mut memory = self.memory.lock().map_err(|e| e.to_string())?;
        for emission in &emissions {
            for (pc, words, _) in emission.source_ranges() {
                memory
                    .protect_code(pc.0, words.len() as u64 * 4, self.cache.protected())
                    .map_err(|e| e.to_string())?;
                if !memory.matches(pc, words).map_err(|e| e.to_string())? {
                    return Err("publication benchmark source changed".into());
                }
            }
        }
        before_publish()?;
        let start = std::time::Instant::now();
        if batch {
            execution
                .publish_batch(emissions, self)
                .map_err(|e| e.to_string())?;
        } else {
            for emission in emissions {
                execution
                    .publish(emission, self)
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(start.elapsed().as_nanos() as u64)
    }
    #[cfg(feature = "probe")]
    pub fn probe_cache_group(&self, pc: GuestPc) -> Option<String> {
        let cache = self.persistent.as_ref()?;
        let (hash, words) = self.memory.lock().ok()?.cache_group(pc).ok()?;
        Some(cache.group(hash, words))
    }

    #[cfg(feature = "probe")]
    pub fn probe_profile_page_limit(&self, pages: usize) {
        assert!(pages <= crate::abi::engine::PROFILE_TOTAL_PAGES);
        self.profile_page_limit.store(pages, Ordering::Relaxed);
    }
    #[cfg(feature = "probe")]
    pub fn probe_preprepare_profiles(&self, enabled: bool) {
        self.preprepare_profile_pages
            .store(enabled, Ordering::Relaxed);
    }
    #[cfg(feature = "probe")]
    pub fn probe_profile_pages(&self) -> usize {
        *self.profile_pages.lock().expect("采样页预算损坏")
    }

    pub fn ready(&self) -> Ready {
        Ready {
            capacity: self.window.capacity,
            pid: sys::pid(),
            syscall_tid: self.syscall_tid.load(Ordering::Acquire),
        }
    }
    /// 创建线程时先返回真实 TID。sentry 完成上游共享栈/Msg 初始化后,
    /// 才通过 start_thread 开门;因此线程不读取半初始化协议区。
    pub fn create_thread(
        self: &Arc<Self>,
        id: u32,
        interrupt: OwnedFd,
    ) -> Result<i32, EngineError> {
        if let Some(control) = &self.control {
            control.ready()?;
        }
        let mut threads = self.threads.lock().expect("执行线程表损坏");
        if self.stop.load(Ordering::Acquire) {
            return Err(EngineError::Stopped);
        }
        if id >= self.config.maximum_threads || threads.contains_key(&id) {
            return Err(EngineError::Configuration("sysmsg 线程句柄重复或超出上限"));
        }
        let gate = Arc::new(StartGate {
            started: Mutex::new(false),
            ready: Condvar::new(),
        });
        let start = Arc::clone(&gate);
        let engine = Arc::clone(self);
        let (sender, receiver) = mpsc::sync_channel(1);
        let join = thread::Builder::new()
            .name(format!("a64-exec-{id}"))
            .spawn(move || {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    engine.executor_loop(id, interrupt, start, sender)
                })) {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => sys::fatal(error),
                    Err(_) => sys::fatal("guest 执行线程发生 panic"),
                }
            })?;
        match receiver.recv() {
            Ok(Ok(tid)) => {
                threads.insert(
                    id,
                    ExecutorThread {
                        gate,
                        join: Some(join),
                    },
                );
                Ok(tid)
            }
            Ok(Err(error)) => {
                let _ = join.join();
                Err(error)
            }
            Err(_) => {
                let _ = join.join();
                Err(EngineError::Stopped)
            }
        }
    }

    pub fn start_thread(&self, id: u32) -> Result<(), EngineError> {
        if self.queue.get().is_none() {
            let queue = self
                .memory
                .lock()
                .expect("映射簿损坏")
                .queue()
                .map_err(EngineError::Configuration)?;
            let _ = self.queue.set(queue);
        }
        let threads = self.threads.lock().expect("执行线程表损坏");
        let executor = threads
            .get(&id)
            .ok_or(EngineError::Configuration("未知 sysmsg 句柄"))?;
        if self.stop.load(Ordering::Acquire) {
            return Err(EngineError::Stopped);
        }
        let mut started = executor.gate.started.lock().expect("线程启动闸损坏");
        if *started {
            return Err(EngineError::Configuration("执行线程已经启动"));
        }
        *started = true;
        executor.gate.ready.notify_one();
        Ok(())
    }

    fn executor_loop(
        self: &Arc<Self>,
        id: u32,
        interrupt: OwnedFd,
        gate: Arc<StartGate>,
        ready: mpsc::SyncSender<Result<i32, EngineError>>,
    ) -> Result<(), EngineError> {
        let tid = sys::native_tid();
        let priority = sys::syscall(
            libc::SYS_setpriority as u64,
            [
                libc::PRIO_PROCESS as u64,
                0,
                self.config.thread_priority as i64 as u64,
                0,
                0,
                0,
            ],
        );
        if priority < 0 {
            log::warn!("执行线程优先级调整失败: {}", -priority);
        }
        let mut tlb = Box::pin(EngineTlb::new(
            self.window.base.0,
            self.window.capacity,
            self.cache.root(),
            ThreadHandle {
                sysmsg_id: id,
                native_tid: tid,
            },
            asm::host_x18(),
        ));
        if self.config.hwcap1 & HWCAP_DIT != 0 {
            tlb.cpu_flags = crate::abi::engine::CPU_DIT;
        }
        let altstack = signal::AltStack::install();
        let _altstack = match altstack {
            Ok(stack) => stack,
            Err(error) => {
                let _ = ready.send(Err(error.into()));
                return Ok(());
            }
        };
        let interrupt = match sys::SignalPipe::bind(interrupt) {
            Ok(pipe) => pipe,
            Err(error) => {
                let _ = ready.send(Err(error.into()));
                return Ok(());
            }
        };
        let registration = match signal::register(tlb.as_mut(), Arc::clone(&self.cache), interrupt)
        {
            Ok(registration) => registration,
            Err(error) => {
                let _ = ready.send(Err(error.into()));
                return Ok(());
            }
        };
        let tlb = registration.tlb();
        if let Err(error) = sys::ExecutionFilter::install() {
            let _ = ready.send(Err(error.into()));
            return Ok(());
        }
        if ready.send(Ok(tid)).is_err() {
            return Ok(());
        }
        let mut started = gate.started.lock().expect("线程启动闸损坏");
        while !*started && !self.stop.load(Ordering::Acquire) {
            started = gate.ready.wait(started).expect("线程启动闸损坏");
        }
        drop(started);
        if self.stop.load(Ordering::Acquire) {
            return Ok(());
        }
        let message_address =
            self.config.sysmsg_stack + u64::from(id) * self.config.per_thread_memory;
        let message = self
            .memory
            .lock()
            .expect("映射簿损坏")
            .private_view(message_address, self.config.per_thread_memory as usize)
            .map_err(EngineError::Configuration)?;
        let thread = ThreadMessage::new(
            message,
            (self.config.shared_stack_offset + self.config.message_offset) as usize,
            id,
            self.config.context_region,
        );
        let queue = self.queue.get().expect("start_thread 已建立队列");
        queue.register_thread();
        while let Some(context) = queue.wait(&thread, &self.stop) {
            self.execute_context(tlb, &thread, queue, context)?;
        }
        Ok(())
    }

    fn enter_execution(&self) -> Option<Execution<'_>> {
        let mut paused = self.paused.lock().expect("暂停闸损坏");
        while *paused != 0 && !self.stop.load(Ordering::Acquire) {
            paused = self.resume.wait(paused).expect("暂停闸损坏");
        }
        if self.stop.load(Ordering::Acquire) {
            return None;
        }
        let execution = self.cache.execution();
        drop(paused);
        Some(execution)
    }

    fn execute_context(
        &self,
        tlb: &EngineTlb,
        thread: &ThreadMessage,
        queue: &Arc<Queue>,
        context: Context,
    ) -> Result<(), EngineError> {
        let mut context = Some(context);
        let mut image = context.as_ref().unwrap().load_image();
        let mut contract = EntryContract::canonical(None);
        let mut restored = true;
        let mut source_checked = false;
        loop {
            let active = context.as_ref().expect("执行者拥有 context");
            if active.consume_interrupt() {
                tlb.pending.fetch_and(!signal::INTERRUPT, Ordering::AcqRel);
                active.deposit(&image, libc::SIGCHLD);
                queue.complete(context.take().unwrap(), thread, FAULT);
                return Ok(());
            }
            let Some(guard) = self.enter_execution() else {
                return Ok(());
            };
            let mut execution = Some(guard);
            // 暂停等待期间也可能收到 sentry 中断。重新入场前再取一次,
            // 防止控制信号合并和 PAUSE 清位使共享中断留在零 syscall 循环。
            if active.consume_interrupt() {
                tlb.pending.fetch_and(!signal::INTERRUPT, Ordering::AcqRel);
                active.deposit(&image, libc::SIGCHLD);
                queue.complete(context.take().unwrap(), thread, FAULT);
                return Ok(());
            }
            let block = match self.block(
                execution.as_ref().unwrap(),
                GuestPc(image.pc),
                contract,
                restored,
                std::mem::take(&mut source_checked),
            ) {
                Ok(block) => block,
                Err(BlockError::Reconsider(key, identity)) => {
                    execution.take();
                    self.retire_selection(key, identity);
                    contract = EntryContract::canonical(None);
                    restored = true;
                    continue;
                }
                Err(BlockError::Reprotect(key, identity)) => {
                    execution.take();
                    self.reprotect_source(key, identity)?;
                    contract = EntryContract::canonical(None);
                    restored = true;
                    continue;
                }
                Err(BlockError::Fetch(FetchError::Changed)) => {
                    let stale = execution
                        .as_ref()
                        .unwrap()
                        .lookup(BlockKey::new(GuestPc(image.pc), contract.id))
                        .filter(|block| !self.entry_matches(block).unwrap_or(false));
                    execution.take();
                    if let Some(block) = stale {
                        self.revoke_source(
                            block.emission.guest_pc.0,
                            u64::from(block.emission.source_bytes),
                        );
                    }
                    contract = EntryContract::canonical(None);
                    restored = true;
                    continue;
                }
                Err(BlockError::Fetch(fetch)) => {
                    let (signo, code) = match fetch {
                        FetchError::Alignment => (libc::SIGBUS, 1),
                        FetchError::Protection => (libc::SIGSEGV, 2),
                        FetchError::Missing => (libc::SIGSEGV, 1),
                        FetchError::Io(error) => return Err(error.into()),
                        FetchError::Changed => unreachable!("并发源码变化已处理"),
                    };
                    // ESR:取指异常,含转换、权限与对齐故障。
                    let error = (0x20u64 << 26)
                        | if signo == libc::SIGBUS {
                            0x21
                        } else if code == 2 {
                            0x0f
                        } else {
                            0x07
                        };
                    active.deposit_fault(&image, &asm::fault_info(signo, code, image.pc), error);
                    queue.complete(context.take().unwrap(), thread, FAULT);
                    return Ok(());
                }
            };
            let generation = execution.as_ref().unwrap().generation();
            if block
                .profile_index
                .is_some_and(|index| !self.preprepare_profile_page(tlb, index))
            {
                execution.take();
                self.stop_sampling(&block);
                contract = EntryContract::canonical(None);
                restored = true;
                continue;
            }
            if block.emission.entry.id.0 == 0 {
                tlb.branches
                    .prepare_target(generation, GuestPc(image.pc), block.address());
            } else {
                // 非 canonical 块不能作为间接入口;仍须撤掉上代提示。
                tlb.branches.synchronize(generation);
            }
            tlb.branches.reset_returns();
            asm::prepare(tlb, &image, active, &block);
            // 冷路径已核对当前块；可变源码的直连仍进入校验前导。
            if let Some(offset) = block.emission.source_check_resume {
                tlb.resume_native
                    .store(block.address().0 + u64::from(offset), Ordering::Release);
            }
            thread.running();
            let mut pending_image = None;
            let mut syscall_handoff = || {
                // 先离开读侧,再交给 sentry。MapFile可以在 syscall
                // 等待期间取得写闸,不会与保留的原生入口帧循环等待。
                execution.take();
                let outgoing = context.take().expect("syscall 的唯一 context 所有者");
                let previous_id = outgoing.id();
                queue.complete(outgoing, thread, SYSCALL);
                let Some(incoming) = queue.wait(thread, &self.stop) else {
                    return false;
                };
                let incoming_image = incoming.load_image();
                let same =
                    previous_id == incoming.id() && asm::can_resume_same(tlb, &incoming_image);
                context = Some(incoming);
                pending_image = Some(incoming_image);
                if !same || context.as_ref().unwrap().interrupt() {
                    return false;
                }
                let Some(guard) = self.enter_execution() else {
                    return false;
                };
                let active = context.as_ref().unwrap();
                let image = pending_image.as_ref().unwrap();
                if active.interrupt() {
                    return false;
                }
                let Some(block) = guard.lookup(BlockKey::new(
                    GuestPc(image.pc),
                    crate::translate::ContractId(0),
                )) else {
                    return false;
                };
                if !self.entry_matches(&block).unwrap_or(false) {
                    return false;
                }
                if block
                    .profile_index
                    .is_some_and(|index| !self.preprepare_profile_page(tlb, index))
                {
                    drop(guard);
                    self.stop_sampling(&block);
                    return false;
                }
                tlb.branches
                    .prepare_target(guard.generation(), GuestPc(image.pc), block.address());
                tlb.branches.reset_returns();
                asm::prepare_same(tlb, image, active, &block);
                if let Some(offset) = block.emission.source_check_resume {
                    tlb.resume_native
                        .store(block.address().0 + u64::from(offset), Ordering::Release);
                }
                thread.running();
                execution = Some(guard);
                pending_image = None;
                #[cfg(feature = "probe")]
                self.syscall_resumes.fetch_add(1, Ordering::Relaxed);
                true
            };
            let boundary = asm::run_with_syscalls(tlb, &mut syscall_handoff);
            if boundary == Boundary::Syscall {
                #[cfg(feature = "probe")]
                self.syscall_switches.fetch_add(1, Ordering::Relaxed);
                execution.take();
                if context.is_none() {
                    return Ok(());
                }
                image = pending_image.take().expect("已领取的 context 完整现场");
                contract = EntryContract::canonical(None);
                restored = true;
                continue;
            }
            image = asm::image(tlb);
            execution.take();
            let active = context.as_ref().expect("边界返回后仍拥有 context");
            restored = false;
            match boundary {
                Boundary::Dispatch | Boundary::Switch => {
                    contract = Self::contract_for(tlb.requested_contract.load(Ordering::Relaxed))?;
                }
                Boundary::SourceCheck => {
                    contract = Self::contract_for(tlb.requested_contract.load(Ordering::Relaxed))?;
                    restored = true;
                    source_checked = true;
                }
                Boundary::Profile => {
                    self.profile_finished(tlb);
                    contract = EntryContract::canonical(None);
                    restored = true;
                }
                Boundary::ProfilePage => {
                    let index = tlb.profile_index.load(Ordering::Relaxed);
                    let identity = tlb.profile_identity.load(Ordering::Relaxed);
                    let block = { self.cache.execution().lookup_id(identity) };
                    if let Some(block) = block {
                        assert_eq!(block.profile_index, Some(index));
                        if !self.prepare_profile_page(tlb, index) {
                            self.stop_sampling(&block);
                        }
                    }
                    contract = EntryContract::canonical(None);
                    restored = true;
                }
                Boundary::InstructionSync => {
                    #[cfg(feature = "probe")]
                    self.maintenance_requests.fetch_add(1, Ordering::Relaxed);
                    // 恢复块可能只是跳转,同页已有目标也必须核对。同步
                    // 函数自身没变时,不能因每次 ISB 而反复重译它。
                    self.synchronize_source(image.pc & !4095, 4096);
                    contract = EntryContract::canonical(None);
                    restored = true;
                }
                Boundary::Syscall => unreachable!("syscall 已在汇编直接交接"),
                Boundary::Fault => {
                    if tlb.code_write_fault.swap(0, Ordering::AcqRel) != 0 {
                        let (info, _) = asm::signal_state(tlb);
                        let address =
                            u64::from_ne_bytes(info[16..24].try_into().expect("故障地址"));
                        self.allow_code_write(address)?;
                        contract = EntryContract::canonical(None);
                        restored = true;
                        continue;
                    }
                    if tlb.fault_signo.load(Ordering::Acquire) != 0 {
                        let (info, error) = asm::signal_state(tlb);
                        let signo = tlb.fault_signo.load(Ordering::Relaxed);
                        // 多数 guest 故障是交给 sentry 的正常按需分页;读源码和格式化
                        // 寄存器只在诊断日志级别下进行。
                        if signo != libc::SIGCHLD as u32
                            && log::log_enabled!(log::Level::Debug)
                            && self.reported_faults.fetch_add(1, Ordering::Relaxed) < 65_536
                        {
                            let words = self
                                .memory
                                .lock()
                                .expect("映射簿损坏")
                                .fetch(GuestPc(image.pc), 4);
                            log::debug!(
                                "guest fault pc={:#x} sp={:#x} signo={} esr={:#x} address={:#x} source={:x?} regs={:x?}",
                                image.pc,
                                image.sp,
                                signo,
                                error,
                                u64::from_ne_bytes(info[16..24].try_into().expect("故障地址")),
                                words,
                                image.regs
                            );
                        }
                        active.deposit_fault(&image, &info, error);
                    } else {
                        active.deposit_fault(
                            &image,
                            &asm::fault_info(libc::SIGILL, 1, image.pc),
                            0,
                        );
                    }
                    queue.complete(context.take().unwrap(), thread, FAULT);
                    return Ok(());
                }
                Boundary::Safepoint => {
                    if tlb.pending.load(Ordering::Acquire) & signal::STOP != 0 {
                        return Ok(());
                    }
                    if active.consume_interrupt() {
                        tlb.pending.fetch_and(!signal::INTERRUPT, Ordering::AcqRel);
                        active.deposit(&image, libc::SIGCHLD);
                        queue.complete(context.take().unwrap(), thread, FAULT);
                        return Ok(());
                    }
                    tlb.pending.fetch_and(!signal::INTERRUPT, Ordering::AcqRel);
                    contract = Self::contract_for(tlb.requested_contract.load(Ordering::Relaxed))?;
                    restored = true;
                }
                Boundary::CacheInvalidate => {
                    #[cfg(feature = "probe")]
                    self.maintenance_requests.fetch_add(1, Ordering::Relaxed);
                    let target = asm::cache_target(tlb);
                    self.synchronize_source(target.0 & !4095, 4096);
                    contract = EntryContract::canonical(None);
                    restored = true;
                }
                Boundary::Stop => return Err(EngineError::Stopped),
            }
        }
    }

    fn block(
        &self,
        execution: &Execution<'_>,
        pc: GuestPc,
        entry: EntryContract,
        restored: bool,
        source_checked: bool,
    ) -> Result<Arc<Block>, BlockError> {
        if let Some(block) = execution.lookup(BlockKey::new(pc, entry.id)) {
            let checked = block.emission.source_check_resume.is_some();
            let policy =
                Self::source_policy(&self.memory.lock().expect("映射簿损坏"), &block.emission);
            if policy != checked || ((restored || checked) && !self.entry_matches(&block)?) {
                return Err(FetchError::Changed.into());
            }
            if source_checked && block.record_source_check() {
                return Err(BlockError::Reprotect(block.key(), block.id));
            }
            if block.emission.tier == CodeTier::Plain {
                let memory = self.memory.lock().expect("映射簿损坏");
                let mut plans = self.optimizations.lock().expect("区域选型损坏");
                if plans
                    .get(&block.key())
                    .is_some_and(|plan| !Self::decision_matches(&memory, plan))
                {
                    if !plans
                        .update(&block.key(), Optimization::reconsider_changed_dependencies)
                        .expect("选型仍存在")
                    {
                        plans.remove(&block.key());
                    }
                    return Err(BlockError::Reconsider(block.key(), block.id));
                }
                if plans.get(&block.key()).is_none() && block.profiling_eligible() {
                    return Err(BlockError::Reconsider(block.key(), block.id));
                }
            }
            return Ok(block);
        }
        let words = self
            .memory
            .lock()
            .expect("映射簿损坏")
            .fetch(pc, MAX_BLOCK_WORDS)?;
        let mut source = block::DecodedBlock::new(pc, words);
        while let Some(required) = source.required_words().filter(|required| {
            *required > source.available_words() && *required <= MAX_REGION_WORDS
        }) {
            let expanded = self.memory.lock().expect("映射簿损坏").fetch(
                pc,
                required
                    .max(source.available_words().saturating_mul(2))
                    .min(MAX_REGION_WORDS),
            )?;
            if expanded.len() <= source.available_words() {
                break;
            }
            source.replace(expanded);
        }
        let group = self
            .persistent
            .as_ref()
            .filter(|_| CacheRuntime::admitted(source.words().len()) || source.profiling_eligible())
            .and_then(|cache| {
                self.memory
                    .lock()
                    .expect("映射簿损坏")
                    .cache_group(pc)
                    .ok()
                    .map(|(fingerprint, count)| cache.group(fingerprint, count))
            });
        if let (Some(cache), Some(group)) = (&self.persistent, &group) {
            cache.prefetch(group);
        }
        let key = BlockKey::new(pc, entry.id);
        let mut optimization = {
            let memory = self.memory.lock().expect("映射簿损坏");
            let mut plans = self.optimizations.lock().expect("区域选型损坏");
            if plans
                .get(&key)
                .is_some_and(|plan| !plan.matches_primary(source.words()))
            {
                plans.remove(&key);
            }
            if plans
                .get(&key)
                .is_some_and(|plan| !Self::decision_matches(&memory, plan))
                && !plans
                    .update(&key, Optimization::reconsider_changed_dependencies)
                    .expect("选型仍存在")
            {
                plans.remove(&key);
            }
            plans.get(&key).cloned()
        };
        let mut force_checked = false;
        let mut allow_bulk = true;
        loop {
            let check_source = force_checked
                || self
                    .memory
                    .lock()
                    .expect("映射簿损坏")
                    .requires_source_check(pc.0, source.words().len() as u64 * 4);
            let prepared =
                self.persistent
                    .as_ref()
                    .zip(group.as_deref())
                    .and_then(|(cache, group)| {
                        cache.candidate(
                            group,
                            pc,
                            entry,
                            check_source,
                            source.words(),
                            |emission| {
                                // 动态选型不持久化；旧Plain不能阻止新执行端重新采样。
                                if optimization.is_none()
                                    && Self::needs_selection(&source, emission)
                                {
                                    return false;
                                }
                                if optimization
                                    .as_ref()
                                    .is_some_and(|plan| !plan.accepts(emission))
                                {
                                    return false;
                                }
                                Self::emission_matches(
                                    &self.memory.lock().expect("映射簿损坏"),
                                    emission,
                                )
                                .unwrap_or(false)
                            },
                        )
                    });
            let imported = prepared.is_some();
            let emission = match if let Some(emission) = prepared {
                Ok(emission)
            } else {
                self.compile_candidate(&source, pc, entry, check_source, &mut optimization)
            } {
                Ok(emission) => emission,
                Err(CompileError::Registers) if source.words().len() > 1 => {
                    source.truncate(source.words().len() / 2);
                    continue;
                }
                Err(error) => {
                    log::error!(
                        "DBT compile failure pc={:#x} contract={} words={:x?}",
                        pc.0,
                        entry.id.0,
                        source.words()
                    );
                    sys::fatal(error)
                }
            };
            // 最终复核与发布共用 Memory 临界区。IC/ISB 的空索引快路径
            // 才不会漏掉已读取旧源码、尚未开放入口的并发候选。
            let mut memory = self.memory.lock().expect("映射簿损坏");
            for (range_pc, words, _) in emission.source_ranges() {
                memory
                    .protect_code(range_pc.0, words.len() as u64 * 4, self.cache.protected())
                    .map_err(FetchError::from)?;
                if !memory.matches(range_pc, words)? {
                    return Err(FetchError::Changed.into());
                }
            }
            let policy = Self::source_policy(&memory, &emission);
            if policy != emission.source_check_resume.is_some() {
                force_checked = policy;
                continue;
            }
            let mut emissions = vec![emission];
            if let (Some(cache), Some(group)) = (&self.persistent, &group)
                && allow_bulk
            {
                let mut code_bytes = emissions[0].code.len() * 4;
                let mut keys = std::collections::BTreeSet::from([BlockKey::new(pc, entry.id)]);
                for candidate in cache.candidates(group, pc, |target, contract| {
                    let key = BlockKey::new(target, contract);
                    !keys.contains(&key) && execution.lookup(key).is_none()
                }) {
                    let key = BlockKey::new(candidate.guest_pc, candidate.entry.id);
                    if emissions.len() == 64 || code_bytes + candidate.code.len() * 4 + 16 > 1 << 20
                    {
                        break;
                    }
                    if keys.contains(&key) || execution.lookup(key).is_some() {
                        continue;
                    }
                    {
                        let plans = self.optimizations.lock().expect("区域选型损坏");
                        if plans.get(&key).map_or_else(
                            || {
                                let source = block::DecodedBlock::new(
                                    candidate.guest_pc,
                                    candidate.source_words.as_slice(),
                                );
                                Self::needs_selection(&source, &candidate)
                            },
                            |plan| !plan.accepts(&candidate),
                        ) {
                            continue;
                        }
                    }
                    if !Self::emission_matches(&memory, &candidate).unwrap_or(false) {
                        continue;
                    }
                    let protected = candidate.source_ranges().all(|(pc, words, _)| {
                        memory
                            .protect_code(pc.0, words.len() as u64 * 4, self.cache.protected())
                            .is_ok()
                    });
                    if !protected || !Self::emission_matches(&memory, &candidate).unwrap_or(false) {
                        continue;
                    }
                    keys.insert(key);
                    code_bytes += candidate.code.len() * 4 + 16;
                    emissions.push(candidate);
                }
            }
            let extra_imports = emissions.len() - 1;
            let primary =
                (emissions[0].tier != CodeTier::Plain).then(|| Arc::new(emissions[0].clone()));
            let block = match execution.publish_batch(emissions, self) {
                Ok(mut blocks) => blocks.remove(0),
                Err(crate::arena::lifecycle::CacheError::ProfileCapacity) => {
                    allow_bulk = false;
                    if extra_imports != 0 {
                        continue;
                    }
                    let primary = primary.expect("普通单块不占采样索引");
                    let plan = Optimization {
                        origin: optimization.as_ref().map_or_else(
                            || OptimizationOrigin::from_emission(&primary),
                            |plan| plan.origin,
                        ),
                        source: primary,
                        dependencies: Vec::new(),
                        preferred: None,
                        selected: CodeTier::Plain,
                        attempts: 2,
                    };
                    self.optimizations
                        .lock()
                        .expect("区域选型损坏")
                        .insert(key, plan.clone());
                    optimization = Some(plan);
                    continue;
                }
                Err(crate::arena::lifecycle::CacheError::Changed) => {
                    return Err(FetchError::Changed.into());
                }
                Err(error) => sys::fatal(error),
            };
            drop(memory);
            if let (Some(cache), Some(group)) = (&self.persistent, &group) {
                if imported {
                    cache.imported();
                } else {
                    cache.store(group, &block.emission);
                }
                for _ in 0..extra_imports {
                    cache.imported();
                }
            }
            self.optimizations
                .lock()
                .expect("区域选型损坏")
                .update(&key, |plan| {
                    if block.emission.tier == CodeTier::Region
                        || plan.source.tier != CodeTier::Region
                    {
                        plan.source = Arc::clone(&block.emission);
                        if block.emission.tier == CodeTier::Region {
                            plan.dependencies.clear();
                        }
                    }
                });
            return Ok(block);
        }
    }

    /// 本地发射与选型记录；导入、最终源码复核和发布仍由block编排。
    fn needs_selection(source: &block::DecodedBlock<'_>, emission: &Emission) -> bool {
        // 同编译器 group 的区域已带有真实构造目标；无循环的调用入口
        // 轨迹同样可复用。普通缓存块尚无决策依赖，不能跳过本地选型。
        emission.tier == CodeTier::Plain
            && (source.profiling_eligible() || source.has_backward_condition())
    }

    fn compile_candidate(
        &self,
        source: &block::DecodedBlock<'_>,
        pc: GuestPc,
        entry: EntryContract,
        check_source: bool,
        selection: &mut Option<Optimization>,
    ) -> Result<Emission, CompileError> {
        let geometry = Geometry::for_capacity(self.window.capacity).expect("已建立跳转表");
        let key = BlockKey::new(pc, entry.id);
        if let Some(plan) = selection.as_ref() {
            return match plan.selected {
                CodeTier::Profiling => source.compile_profiled(entry, geometry, check_source),
                CodeTier::Plain => source.compile(entry, geometry, check_source),
                CodeTier::Region => {
                    match self.build_region(
                        &mut self.memory.lock().expect("映射簿损坏"),
                        pc,
                        source.words(),
                        plan.goal(),
                        entry,
                        check_source,
                    ) {
                        RegionDecision::Region(emission) => Ok(*emission),
                        RegionDecision::NoRegion(dependencies) => {
                            let mut terminal = plan.clone();
                            terminal.selected = CodeTier::Plain;
                            terminal.preferred = None;
                            terminal.dependencies = dependencies;
                            self.optimizations
                                .lock()
                                .expect("区域选型损坏")
                                .insert(key, terminal.clone());
                            *selection = Some(terminal);
                            source.compile(entry, geometry, check_source)
                        }
                    }
                }
            };
        }
        if !source.has_backward_condition() {
            return source.compile_profiled(entry, geometry, check_source);
        }
        let (emission, dependencies) = match self.build_region(
            &mut self.memory.lock().expect("映射簿损坏"),
            pc,
            source.words(),
            block::RegionGoal::Loop,
            entry,
            check_source,
        ) {
            RegionDecision::Region(emission) => (Ok(*emission), Vec::new()),
            RegionDecision::NoRegion(dependencies) => {
                (source.compile(entry, geometry, check_source), dependencies)
            }
        };
        emission.inspect(|emission| {
            let plan = Optimization {
                origin: OptimizationOrigin::Loop,
                source: Arc::new(emission.clone()),
                dependencies,
                preferred: None,
                selected: emission.tier,
                attempts: if emission.tier == CodeTier::Region {
                    1
                } else {
                    2
                },
            };
            self.optimizations
                .lock()
                .expect("区域选型损坏")
                .insert(key, plan.clone());
            *selection = Some(plan);
        })
    }

    fn entry_matches(&self, block: &Block) -> Result<bool, FetchError> {
        Self::emission_matches(&self.memory.lock().expect("映射簿损坏"), &block.emission)
    }

    fn source_policy(memory: &Memory, emission: &Emission) -> bool {
        emission
            .source_ranges()
            .any(|(pc, words, _)| memory.requires_source_check(pc.0, words.len() as u64 * 4))
    }
    fn emission_matches(memory: &Memory, emission: &Emission) -> Result<bool, FetchError> {
        if Self::source_policy(memory, emission) != emission.source_check_resume.is_some() {
            return Ok(false);
        }
        for (pc, words, _) in emission.source_ranges() {
            if !memory.matches(pc, words)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn decision_matches(memory: &Memory, plan: &Optimization) -> bool {
        Self::emission_matches(memory, &plan.source).unwrap_or(false)
            && plan
                .dependencies
                .iter()
                .all(|range| memory.matches(range.pc, &range.words).unwrap_or(false))
    }

    fn build_region(
        &self,
        memory: &mut Memory,
        pc: GuestPc,
        words: &[u32],
        goal: block::RegionGoal,
        entry: EntryContract,
        checked: bool,
    ) -> RegionDecision {
        let geometry = Geometry::for_capacity(self.window.capacity).expect("已建立跳转表");
        let mut sources = Vec::new();
        let mut decision = None;
        let mut checked = checked;
        for _ in 0..MAX_BLOCK_WORDS {
            match block::compile_region(pc, words, &sources, goal, entry, geometry, checked) {
                Ok(block::RegionCompilation::NeedSource(target)) => {
                    let Ok(words) = memory.fetch(target, MAX_BLOCK_WORDS) else {
                        break;
                    };
                    if words.is_empty()
                        || sources
                            .iter()
                            .any(|source: &SourceRange| source.pc == target)
                    {
                        break;
                    }
                    sources.push(SourceRange::new(target, words));
                }
                Ok(block::RegionCompilation::Ready(emission)) => {
                    let dependencies: Vec<_> = emission
                        .source_ranges()
                        .map(|(pc, words, _)| SourceRange::new(pc, words.to_vec()))
                        .collect();
                    for range in &dependencies {
                        if memory
                            .protect_code(
                                range.pc.0,
                                range.words.len() as u64 * 4,
                                self.cache.protected(),
                            )
                            .is_err()
                            || !memory.matches(range.pc, &range.words).unwrap_or(false)
                        {
                            return RegionDecision::NoRegion(dependencies);
                        }
                    }
                    let policy = Self::source_policy(memory, &emission);
                    if policy != checked {
                        checked = policy;
                        continue;
                    }
                    return RegionDecision::Region(emission);
                }
                Ok(block::RegionCompilation::NoRegion(dependencies)) => {
                    decision = Some(dependencies);
                    break;
                }
                Err(error) => sys::fatal(error),
            }
        }
        let dependencies = decision.unwrap_or_else(|| {
            let mut dependencies = vec![SourceRange::new(pc, words.to_vec())];
            dependencies.extend(sources);
            dependencies
        });
        for range in &dependencies {
            let _ = memory.protect_code(
                range.pc.0,
                range.words.len() as u64 * 4,
                self.cache.protected(),
            );
        }
        RegionDecision::NoRegion(dependencies)
    }
    fn preprepare_profile_page(&self, tlb: &EngineTlb, index: u32) -> bool {
        #[cfg(feature = "probe")]
        if !self.preprepare_profile_pages.load(Ordering::Relaxed) {
            return true;
        }
        self.prepare_profile_page(tlb, index)
    }

    fn prepare_profile_page(&self, tlb: &EngineTlb, index: u32) -> bool {
        #[cfg(feature = "probe")]
        if tlb.profile_roots[index as usize / crate::abi::engine::PROFILE_PAGE_SLOTS]
            .load(Ordering::Relaxed)
            == 0
            && *self.profile_pages.lock().expect("采样页预算损坏")
                >= self.profile_page_limit.load(Ordering::Relaxed)
        {
            return false;
        }
        asm::prepare_profile_page(tlb, index, &self.profile_pages)
    }

    fn profile_finished(&self, tlb: &EngineTlb) {
        let (identity, target, samples, hits) = asm::profile_snapshot(tlb);
        if samples != 64 {
            return;
        }
        // 与失效使用同一编排锁；旧采样不得在失效后重新写回选型。
        let _serialized = self.mutation.lock().expect("失效编排锁损坏");
        let block = { self.cache.execution().lookup_id(identity) };
        let Some(block) = block else {
            return;
        };
        if !self.entry_matches(&block).unwrap_or(false) {
            return;
        }
        let key = block.key();
        let mut plans = self.optimizations.lock().expect("区域选型损坏");
        let (attempts, origin) = plans.get(&key).map_or_else(
            || {
                (
                    u8::from(block.emission.tier == CodeTier::Region),
                    OptimizationOrigin::from_emission(&block.emission),
                )
            },
            |plan| (plan.attempts, plan.origin),
        );
        let (selected, attempts, preferred) =
            Self::profile_selection(block.emission.tier, origin, attempts, target, hits);
        plans.insert(
            key,
            Optimization {
                origin,
                source: Arc::clone(&block.emission),
                dependencies: Vec::new(),
                selected,
                attempts,
                preferred,
            },
        );
        drop(plans);
        self.pause();
        self.cache.mutation().retire(block.key(), block.id);
        if let Some(callee) = Self::sampled_callee(&block.emission, GuestPc(target), samples, hits)
        {
            self.promote_callee(
                callee,
                GuestPc(block.emission.guest_pc.0 + u64::from(block.emission.source_bytes)),
            );
        }
        self.unpause();
    }

    fn profile_selection(
        tier: CodeTier,
        origin: OptimizationOrigin,
        attempts: u8,
        target: u64,
        hits: u32,
    ) -> (CodeTier, u8, Option<GuestPc>) {
        match tier {
            CodeTier::Profiling if hits >= 58 && attempts < 2 && target & 3 == 0 => {
                (CodeTier::Region, attempts + 1, Some(GuestPc(target)))
            }
            // 入口区域的普通根没有独立采样出口，不能用内部侧出口
            // 假装成根指令的样本，也不发布没有计数器的 Profiling。
            CodeTier::Region if origin != OptimizationOrigin::Exit => (CodeTier::Plain, 2, None),
            CodeTier::Region if attempts < 2 => (CodeTier::Profiling, attempts, None),
            _ => (CodeTier::Plain, attempts, None),
        }
    }

    fn stop_sampling(&self, expected: &Block) {
        let _serialized = self.mutation.lock().expect("失效编排锁损坏");
        let block = { self.cache.execution().lookup(expected.key()) };
        let Some(block) = block.filter(|block| block.id == expected.id) else {
            return;
        };
        let mut plans = self.optimizations.lock().expect("区域选型损坏");
        let origin = plans.get(&block.key()).map_or_else(
            || OptimizationOrigin::from_emission(&block.emission),
            |plan| plan.origin,
        );
        plans.insert(
            block.key(),
            Optimization {
                origin,
                source: Arc::clone(&block.emission),
                dependencies: Vec::new(),
                preferred: None,
                selected: CodeTier::Plain,
                attempts: 2,
            },
        );
        drop(plans);
        self.pause();
        self.cache.mutation().retire(block.key(), block.id);
        self.unpause();
    }

    fn retire_selection(&self, key: BlockKey, identity: BlockId) {
        let _serialized = self.mutation.lock().expect("失效编排锁损坏");
        self.pause();
        self.cache.mutation().retire(key, identity);
        self.unpause();
    }

    /// 已持有失效编排锁且所有执行者暂停；调用已在逻辑上完成。
    fn sampled_callee(
        source: &Emission,
        target: GuestPc,
        samples: u32,
        hits: u32,
    ) -> Option<GuestPc> {
        if source.tier != CodeTier::Profiling || samples != 64 || hits < 58 || target.0 & 3 != 0 {
            return None;
        }
        let &word = source.source_words.last()?;
        let pc = source.guest_pc.0 + u64::from(source.source_bytes) - 4;
        matches!(
            crate::isa::decode(word, pc).action,
            Action::Branch(Branch::Direct { link: true, .. } | Branch::Indirect { link: true, .. })
        )
        .then_some(target)
    }

    /// 调用者持有 mutation 编排锁且执行者已暂停,覆盖取源至发布。
    fn promote_callee(&self, target: GuestPc, continuation: GuestPc) {
        let key = BlockKey::new(target, EntryContract::canonical(None).id);
        let existing = { self.cache.execution().lookup(key) };
        if existing
            .as_ref()
            .is_some_and(|block| block.emission.tier != CodeTier::Plain)
        {
            return;
        }
        let mut memory = self.memory.lock().expect("映射簿损坏");
        let Ok(mut words) = memory.fetch(target, MAX_BLOCK_WORDS) else {
            return;
        };
        if let Some(block) = &existing
            && words.starts_with(&block.emission.source_words)
        {
            words.truncate(block.emission.source_words.len());
        }
        let source = block::DecodedBlock::new(target, &words);
        if source.words().is_empty() || source.profiling_eligible() {
            return;
        }
        {
            let mut plans = self.optimizations.lock().expect("区域选型损坏");
            if plans.get(&key).is_some_and(|plan| {
                plan.matches_primary(source.words())
                    && Self::decision_matches(&memory, plan)
                    && !(plan.origin == OptimizationOrigin::Loop
                        && plan.selected == CodeTier::Plain)
            }) {
                return;
            }
            plans.remove(&key);
        }
        let checked = memory.requires_source_check(target.0, source.words().len() as u64 * 4);
        let geometry = Geometry::for_capacity(self.window.capacity).expect("已建立跳转表");
        let Ok(plain) = source.compile(EntryContract::canonical(None), geometry, checked) else {
            return;
        };
        let (region, dependencies) = match self.build_region(
            &mut memory,
            target,
            source.words(),
            block::RegionGoal::Return(continuation),
            EntryContract::canonical(None),
            checked,
        ) {
            RegionDecision::Region(emission) => (Some(*emission), Vec::new()),
            RegionDecision::NoRegion(dependencies) => (None, dependencies),
        };
        drop(memory);
        if let Some(block) = &existing
            && region.is_some()
        {
            if self.cache.mutation().retire(key, block.id) == 0 {
                return;
            }
        } else if existing.is_none() && self.cache.execution().lookup(key).is_some() {
            return;
        }
        let selected = if region.is_some() {
            CodeTier::Region
        } else {
            CodeTier::Plain
        };
        let snapshot = Arc::new(region.as_ref().unwrap_or(&plain).clone());
        self.optimizations.lock().expect("区域选型损坏").insert(
            key,
            Optimization {
                origin: OptimizationOrigin::Callee,
                source: snapshot,
                dependencies: if region.is_some() {
                    Vec::new()
                } else {
                    dependencies
                },
                preferred: Some(continuation),
                selected,
                attempts: 1,
            },
        );
        if let Some(region) = region {
            match self.cache.execution().publish(region, self) {
                Ok(block) => {
                    self.optimizations
                        .lock()
                        .expect("区域选型损坏")
                        .update(&key, |plan| plan.source = Arc::clone(&block.emission))
                        .expect("callee 选型已登记");
                }
                Err(crate::arena::lifecycle::CacheError::ProfileCapacity) => {
                    let mut plans = self.optimizations.lock().expect("区域选型损坏");
                    plans
                        .update(&key, |plan| {
                            plan.selected = CodeTier::Plain;
                            plan.attempts = 2;
                        })
                        .expect("callee 选型已登记");
                }
                Err(error) => sys::fatal(error),
            }
        }
    }
    fn forget_optimizations(&self, start: u64, length: u64) {
        self.optimizations
            .lock()
            .expect("区域选型损坏")
            .forget(start, length);
    }

    fn revoke_source(&self, start: u64, length: u64) {
        let _serialized = self.mutation.lock().expect("失效编排锁损坏");
        self.pause();
        let mutation = self.cache.mutation();
        let mut memory = self.memory.lock().expect("映射簿损坏");
        for (address, bytes) in memory.aliases(start, length) {
            memory.forget_cache_group(address, bytes);
            self.forget_optimizations(address, bytes);
            mutation.invalidate(GuestPc(address), bytes);
        }
        drop(memory);
        drop(mutation);
        self.unpause();
    }

    fn synchronize_source(&self, start: u64, length: u64) {
        let _serialized = self.mutation.lock().expect("失效编排锁损坏");
        {
            let mut memory = self.memory.lock().expect("映射簿损坏");
            let aliases = memory.aliases(start, length);
            // 即使没有旧译码,先前缓存的分组指纹也不能跨发布指令沿用。
            for &(address, bytes) in &aliases {
                memory.forget_cache_group(address, bytes);
            }
            let owners = self.source_owners(&aliases);
            if owners.is_empty() {
                // 没有旧使用者时,下次发布会重新保护并复核源码。
                // 这里只清策略缓存,不并发撤销宿主保护或故障标记。
                for (address, bytes) in aliases {
                    memory.finish_code_write(address, bytes);
                }
                return;
            }
            if !Self::sources_changed(&memory, &owners) {
                return;
            }
        }
        self.pause();
        let mutation = self.cache.mutation();
        let mut memory = self.memory.lock().expect("映射簿损坏");
        let aliases = memory.aliases(start, length);
        // 取得写闸后重查,当前已匹配时不能按过期读侧快照继续失效。
        if Self::sources_changed(&memory, &self.source_owners(&aliases)) {
            for (address, bytes) in aliases {
                memory.forget_cache_group(address, bytes);
                self.forget_optimizations(address, bytes);
                mutation.invalidate(GuestPc(address), bytes);
                memory.finish_code_write(address, bytes);
            }
        }
        drop(memory);
        drop(mutation);
        self.unpause();
    }

    fn source_owners(&self, aliases: &[(u64, u64)]) -> Vec<Arc<Emission>> {
        let mut owners = Vec::new();
        for &(address, bytes) in aliases {
            owners.extend(self.cache.source_owners(GuestPc(address), bytes));
        }
        owners.sort_unstable_by_key(|emission| BlockKey::new(emission.guest_pc, emission.entry.id));
        owners.dedup_by_key(|emission| BlockKey::new(emission.guest_pc, emission.entry.id));
        owners
    }

    fn sources_changed(memory: &Memory, owners: &[Arc<Emission>]) -> bool {
        owners.iter().any(|emission| {
            emission
                .source_ranges()
                .any(|(pc, words, _)| !memory.matches(pc, words).unwrap_or(false))
        })
    }

    fn reprotect_source(&self, key: BlockKey, identity: BlockId) -> Result<(), EngineError> {
        let _serialized = self.mutation.lock().expect("失效编排锁损坏");
        self.pause();
        let result = (|| {
            let mutation = self.cache.mutation();
            let Some(block) = mutation.lookup(key).filter(|block| block.id == identity) else {
                return Ok(());
            };
            let mut memory = self.memory.lock().expect("映射簿损坏");
            let Some(pages) = memory.reprotect_code(
                block
                    .emission
                    .source_ranges()
                    .map(|(pc, words, _)| (pc.0, words.len() as u64 * 4)),
                self.cache.protected(),
            )?
            else {
                return Ok(());
            };
            // 写保护之后复核实际源码。变化或取源失败时仍撤掉旧版本,
            // 下一次正常取块按当前源码或真实取指错误继续。
            let unchanged = Self::emission_matches(&memory, &block.emission).unwrap_or(false);
            for page in pages {
                if unchanged {
                    memory.finish_code_write(page, 4096);
                }
                memory.forget_cache_group(page, 4096);
                self.forget_optimizations(page, 4096);
                mutation.invalidate(GuestPc(page), 4096);
            }
            Ok(())
        })();
        self.unpause();
        result
    }

    fn map(&self, args: [u64; 6]) -> i64 {
        if args[2] & libc::PROT_WRITE as u64 == 0
            && args[3] & libc::MAP_FIXED as u64 != 0
            && let Some(result) = self.mutate_data(args[0], args[1], |memory| memory.map(args))
        {
            return result;
        }
        self.mutate(args[0], args[1], |memory, mutation| {
            let result = memory.map(args);
            if result < 0
                || args[2] & libc::PROT_WRITE as u64 == 0
                || args[0] >= self.window.capacity
            {
                return result;
            }
            let aliases = memory.aliases(args[0], args[1]);
            let owners = self.source_owners(&aliases);
            let mut policy_changed = false;
            for emission in owners {
                for (pc, words, _) in emission.source_ranges() {
                    let bytes = words.len() as u64 * 4;
                    if let Err(error) = memory.protect_code(pc.0, bytes, self.cache.protected()) {
                        memory.mark_code_mutable(pc.0, bytes);
                        log::warn!("后建源码别名无法保护,保留源码检查: {error}");
                    }
                }
                policy_changed |= Self::source_policy(memory, &emission)
                    != emission.source_check_resume.is_some();
            }
            if policy_changed {
                for (address, bytes) in aliases {
                    memory.forget_cache_group(address, bytes);
                    self.forget_optimizations(address, bytes);
                    mutation.invalidate(GuestPc(address), bytes);
                }
            }
            result
        })
    }

    fn unmap(&self, args: [u64; 6]) -> i64 {
        let projected = self
            .memory
            .lock()
            .expect("映射簿损坏")
            .projected_unmap_length(args[0], args[1]);
        self.mutate_data(args[0], projected, |memory| memory.unmap(args[0], args[1]))
            .unwrap_or_else(|| {
                self.mutate(args[0], projected, |memory, _| {
                    memory.unmap(args[0], args[1])
                })
            })
    }

    fn protect(&self, args: [u64; 6]) -> i64 {
        self.mutate_data(args[0], args[1], |memory| {
            memory.protect(args[0], args[1], args[2])
        })
        .unwrap_or_else(|| {
            self.mutate(args[0], args[1], |memory, _| {
                memory.protect(args[0], args[1], args[2])
            })
        })
    }

    /// mmap 只允许不含 PROT_WRITE 的请求;已有映射的 mprotect/munmap
    /// 没有新 backing。原生 stub 私有区始终走既有暂停路径。
    fn mutate_data(
        &self,
        start: u64,
        length: u64,
        operation: impl FnOnce(&mut Memory) -> i64,
    ) -> Option<i64> {
        if start & 4095 != 0
            || length == 0
            || length & 4095 != 0
            || start
                .checked_add(length)
                .is_none_or(|end| end > self.window.capacity)
        {
            return None;
        }
        let _serialized = self.mutation.lock().expect("失效编排锁损坏");
        let mut memory = self.memory.lock().expect("映射簿损坏");
        let aliases = memory.aliases(start, length);
        if !self.source_owners(&aliases).is_empty() {
            return None;
        }
        // 与最终发布共用 Memory 临界区。没有旧源码使用者时不暂停执行者;
        // 真实映射、权限与错误仍由 Memory 处理,不跳过宿主系统调用。
        for (address, bytes) in aliases {
            memory.forget_cache_group(address, bytes);
            self.forget_optimizations(address, bytes);
        }
        if let Err(error) = memory.clear_code_protection(start, length, self.cache.protected()) {
            return Some(-i64::from(error.raw_os_error().unwrap_or(libc::EIO)));
        }
        memory.finish_code_write(start, length);
        Some(operation(&mut memory))
    }

    fn mutate(
        &self,
        start: u64,
        length: u64,
        operation: impl FnOnce(&mut Memory, &Mutation<'_>) -> i64,
    ) -> i64 {
        let _serialized = self.mutation.lock().expect("失效编排锁损坏");
        self.pause();
        let mutation = self.cache.mutation();
        let mut memory = self.memory.lock().expect("映射簿损坏");
        for (address, bytes) in memory.aliases(start, length) {
            memory.forget_cache_group(address, bytes);
            self.forget_optimizations(address, bytes);
            mutation.invalidate(GuestPc(address), bytes);
        }
        let result = match memory.clear_code_protection(start, length, self.cache.protected()) {
            Ok(()) => {
                memory.finish_code_write(start, length);
                operation(&mut memory, &mutation)
            }
            Err(error) => -i64::from(error.raw_os_error().unwrap_or(libc::EIO)),
        };
        drop(memory);
        drop(mutation);
        self.unpause();
        result
    }

    fn allow_code_write(&self, address: u64) -> Result<(), EngineError> {
        let _serial = self.mutation.lock().expect("失效编排锁损坏");
        self.pause();
        let result = {
            let mutation = self.cache.mutation();
            let mut memory = self.memory.lock().expect("映射簿损坏");
            memory
                .code_write_fault(address, self.cache.protected())
                .map(|aliases| {
                    for (pc, bytes) in aliases {
                        self.forget_optimizations(pc, bytes);
                        mutation.invalidate(GuestPc(pc), bytes);
                    }
                })
        };
        self.unpause();
        result?;
        #[cfg(feature = "probe")]
        self.code_write_faults.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn pause(&self) {
        #[cfg(feature = "probe")]
        self.pause_calls.fetch_add(1, Ordering::Relaxed);
        let mut count = self.paused.lock().expect("暂停闸损坏");
        *count = count.checked_add(1).expect("暂停租约计数溢出");
        signal::request(&self.cache, signal::PAUSE);
    }
    fn unpause(&self) {
        let mut count = self.paused.lock().expect("暂停闸损坏");
        assert!(*count != 0, "重复归还暂停租约");
        *count -= 1;
        if *count == 0 {
            signal::clear(&self.cache, signal::PAUSE);
            self.resume.notify_all();
        }
    }

    fn syscall_loop(&self) {
        let mut sequence = 1u32;
        while let Some(request) = self.syscall.wait(sequence, &self.stop) {
            let args = request.arguments;
            let result = match request.number as libc::c_long {
                libc::SYS_mmap => self.map(args),
                libc::SYS_munmap => self.unmap(args),
                libc::SYS_mprotect => self.protect(args),
                // membarrier 的参数不含 guest 指针,仅承担宿主内存屏障。
                libc::SYS_membarrier => sys::syscall(request.number, args),
                _ => -i64::from(libc::ENOSYS),
            };
            self.syscall.respond(result, &self.stop);
            sequence = request.sequence.wrapping_add(1);
        }
    }

    pub fn stop(&self) {
        // 并发 Binder/析构调用不能因 stop 已置位就提前报告清理完成。
        // 所有返回者都等待线程和观察者的同一次回收。
        let _serial = self.stop_serial.lock().expect("停止编排锁损坏");
        if self.stop.swap(true, Ordering::AcqRel) {
            return;
        }
        signal::request(&self.cache, signal::STOP);
        let tid = self.syscall_tid.load(Ordering::Acquire);
        if tid > 0 {
            sys::syscall(
                libc::SYS_tgkill as u64,
                [sys::pid() as u64, tid as u64, libc::SIGCHLD as u64, 0, 0, 0],
            );
        }
        self.syscall.stop_waiter();
        if let Some(queue) = self.queue.get() {
            queue.stop_waiters();
        }
        {
            let _paused = self.paused.lock().expect("暂停闸损坏");
            self.resume.notify_all();
        }
        let mut threads = self.threads.lock().expect("执行线程表损坏");
        for executor in threads.values() {
            let _started = executor.gate.started.lock().expect("线程启动闸损坏");
            executor.gate.ready.notify_all();
        }
        let joins: Vec<JoinHandle<()>> = threads
            .values_mut()
            .filter_map(|executor| executor.join.take())
            .collect();
        drop(threads);
        for join in joins {
            let _ = join.join();
        }
        if let Some(join) = self.syscall_join.lock().expect("syscall 线程表损坏").take() {
            let _ = join.join();
        }
        if let Some(cache) = &self.persistent {
            cache.stop();
        }
        if let Some(control) = &self.control {
            control.stop();
        }
    }
}

impl Symbols for Engine {
    fn synchronize_publication(&self) -> Result<(), std::io::Error> {
        signal::synchronize_publication(&self.cache)
    }
    fn window_base(&self) -> u64 {
        self.window.base.0
    }
    fn address(&self, symbol: RuntimeSymbol) -> Option<HostAddress> {
        asm::symbol(symbol)
    }
}

impl Engine {
    fn contract_for(id: u32) -> Result<EntryContract, EngineError> {
        let pin = match id {
            0 => None,
            1..=31 => Some(Base::Gpr(Reg::new(id as u8 - 1).expect("契约寄存器"))),
            32 => Some(Base::Sp),
            _ => return Err(EngineError::Configuration("生成码返回了未知入口契约")),
        };
        Ok(EntryContract::canonical(pin))
    }
}
