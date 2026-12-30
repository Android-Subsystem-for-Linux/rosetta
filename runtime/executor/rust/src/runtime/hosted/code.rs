mod coherence;
mod deopt;

use crate::{
    backend::{Artifact, CachedPackage, Compiler, MaterializedPackage},
    frontend::{Block, MAX_SOURCE_BYTES},
    runtime::{Admissions, Arena, Cache, CachePool, Executable, JumpTables, memory::AddressSpace},
    soft_mmu::{SoftMmuMode, SoftMmuPlan},
    source::{Isa, Source},
    target::{Target, X64FastRound, X64TsoMode},
};
use asl_abi_shim::{ExecutionConfig, ExecutionNanMode, ExecutionRoundMode, ExecutionTsoMode};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
};

/// 按实际字节复用产物的目录；`entries` 是原生目标唯一的强所有者。
pub(super) struct Code {
    /// attach 时的基础编译条件；持久缓存池按实际 `Target` 分组隔离。
    pub target: Target,
    /// 当前地址空间的 x64 编译条件：`target` 叠加执行映像配置，见 [`Self::select_x64`]。
    x64_target: Target,
    /// 执行映像配置的直接调用缓存地址；x64 INT3 产物按其中的条目折叠，见 [`Self::select_x64`]。
    bridge_cache: u64,
    /// 执行映像配置的原生代码位图地址；复用给不同配置的地址空间时撤销旧 x64 产物。
    native_code_bitmap: u64,
    /// 执行映像配置的原生代码位图排他 VA 上界；复用给不同配置的地址空间时撤销旧 x64 产物。
    native_code_va_limit: u64,
    arena: Arena,
    entries: BTreeMap<(u64, Isa), Arc<Executable>>,
    /// 已撤销、但执行线程可能仍在其机器码中的产物，以及只执行一次的产物；
    /// 写许可排空全部执行者时释放。
    retired: Vec<Arc<Executable>>,
    /// 曾因来源失效撤销过产物的页，即 JIT 一类运行时改写的代码。其产物
    /// 不查询也不写入持久缓存：内容不会在下次运行中重现，写入只增加后台
    /// I/O。对应 Box64 DynaCache 只序列化文件映射。整体回收不清除。
    rewritten: BTreeSet<u64>,
    /// 折叠了 guest 数据的产物按数据页登记（页，入口，ISA）。数据不在来源附近，按页查
    /// 找；只增不减，查询时跳过已不在目录或不再读该页的项，整体回收时清空。
    readers: BTreeSet<(u64, u64, Isa)>,
    /// 写入过跳转表的产物，可能多出已被撤下的项。映射编辑与写入只需撤下准入的产物，
    /// 地址随机化下 `entries` 会积累大量不再准入的旧地址产物，不必逐个查看。
    admitted: BTreeSet<(u64, Isa)>,
    fetch: Arc<Executable>,
    /// 常驻取码探针之后的 Arena 位置；整体回收退回到这里。
    reusable: usize,
    tables: Arc<JumpTables>,
    translator: Translator,
    revision: u64,
    /// 代码区成功整体回收的代际，仅在 Code 锁内读写，用于合并同代满额请求。
    arena_epoch: u64,
    /// 本地址空间已编译过的 x64 扩展状态特性位图（`Frame::X64_FEATURE_YMM` | `Frame::X64_FEATURE_X87`）。
    /// 只在发布含对应指令的 x64 产物时单调置位，仅在整窗归还复用时清零。
    x64_features: Arc<AtomicU32>,
    /// 16 KiB 宿主子页虚拟化是否启用；决定常驻探针与瞬态单步的编译模式。
    subpage_mode: bool,
    /// 已升级为局部 Soft-MMU 的热 Mixed 故障 guest PC 集合；整体回收保留，整窗归还清空。
    deopt_pcs: BTreeSet<u64>,
    /// 已升级为非对齐 TSO 精确展开的 x64 访存 guest PC 集合；整体回收保留，整窗归还清空。
    tso_unaligned_pcs: BTreeSet<u64>,
    /// 尚未达到去优化阈值（`DEOPT_THRESHOLD`）的 Mixed 故障 PC 命中计数。
    mixed_hits: HashMap<u64, u32>,
}

impl Code {
    /// 每个 Hosted 实例的 L1 代码区预算（64 MiB 稀疏 `memfd`，仍在 ARM64 `B` ±128 MiB 跳程内）；
    /// 满额后整体回收并按需从 L2 持久缓存回填。
    pub(super) const ARENA_BYTES: usize = 64 * 1024 * 1024;

    #[cfg(test)]
    pub(super) fn new(
        target: Target,
        arena_bytes: usize,
        cache_directory: Option<std::path::PathBuf>,
    ) -> io::Result<Self> {
        Self::new_with_subpage(target, arena_bytes, cache_directory, false)
    }

    pub(super) fn new_with_subpage(
        target: Target,
        arena_bytes: usize,
        cache_directory: Option<std::path::PathBuf>,
        subpage_mode: bool,
    ) -> io::Result<Self> {
        let tables = Arc::new(JumpTables::new()?);
        let mut arena = Arena::linked(arena_bytes, Arc::clone(&tables))?;
        // 仅供 process_vm_readv 的首字节真实故障冷回退：LDR W0,[X0]。
        // 16 KiB 子页模式下按 `SingleStep` 编译以经平坦 PTE 访问别名槽。
        let source = Source::new(Isa::A64, 0, 0xb940_0000u32.to_le_bytes().as_slice())
            .expect("one A64 load");
        let fetch_mode = if subpage_mode {
            SoftMmuMode::SingleStep
        } else {
            SoftMmuMode::Direct
        };
        let fetch = Compiler::compile_with(source, target, fetch_mode).map_err(io::Error::other)?;
        #[cfg(any(test, feature = "emission"))]
        crate::runtime::emission::capture(&fetch);
        let fetch = arena.publish_unlinked(&fetch)?;
        let translator = Translator {
            pool: Arc::new(CachePool::new(target, cache_directory)?),
        };
        Ok(Self {
            target,
            x64_target: target,
            bridge_cache: 0,
            native_code_bitmap: 0,
            native_code_va_limit: 0,
            reusable: arena.used(),
            arena,
            entries: BTreeMap::new(),
            retired: Vec::new(),
            rewritten: BTreeSet::new(),
            readers: BTreeSet::new(),
            admitted: BTreeSet::new(),
            fetch,
            tables,
            translator,
            revision: 0,
            arena_epoch: 0,
            x64_features: Arc::new(AtomicU32::new(0)),
            subpage_mode,
            deopt_pcs: BTreeSet::new(),
            tso_unaligned_pcs: BTreeSet::new(),
            mixed_hits: HashMap::new(),
        })
    }

    pub(super) fn x64_features(&self) -> Arc<AtomicU32> {
        Arc::clone(&self.x64_features)
    }

    /// 供跳转表准入、比对与撤下统一使用的原生入口地址：
    /// 非 DIT 下 `ExecutionEntry::Return` 直跳 `shim_interwork_bridge_return`，省去 Arena 跳板。
    pub(super) fn admit_entry_for(target: Target, executable: &Executable) -> u64 {
        let entry = executable.native_entry();
        if entry != 0
            && !target.guest_a64().dit()
            && executable
                .execution_entry()
                .is_some_and(|binding| binding.entry == crate::execution::ExecutionEntry::Return)
        {
            crate::runtime::asm::interwork_bridge_return()
        } else {
            entry
        }
    }

    pub(super) fn admit_entry(&self, executable: &Executable) -> u64 {
        Self::admit_entry_for(self.target, executable)
    }

    pub(super) fn arena_epoch(&self) -> u64 {
        self.arena_epoch
    }

    /// 当前是否只剩常驻探针；此时发布仍失败说明单个产物超出整个代码区。
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.arena.used() == self.reusable
    }

    /// 代码区满额时整体回收：撤销全部入口与索引并从头复用 Arena，与
    /// QEMU 的 tb_flush 相同。被回收的代码按需重新编译。
    ///
    /// # Safety
    /// 调用方持 RunControl 写许可，已排空所有执行者；`entries` 之外没有
    /// 会被执行的 Executable 句柄。
    pub(super) unsafe fn flush(&mut self) -> io::Result<()> {
        self.clear_entries();
        self.mixed_hits.clear();
        // 跳转表随之清空；新代码覆盖旧地址，每个执行线程重新入场时先执行 ISB。
        // SAFETY: 沿用 `flush` 前提：已排空全部执行者，且所有旧入口已从目录移除。
        unsafe { self.arena.rewind(self.reusable) }?;
        self.arena_epoch += 1;
        Ok(())
    }

    /// 地址空间整窗释放（executor 归还复用）：清掉改写页历史并释放全部跳转表叶。
    /// Arena 非空时同步回收代码区并推进代际；Arena 已空时仍清理残留叶与改写页历史。
    /// 返回是否实际回收了非空 Arena。
    ///
    /// # Safety
    /// 调用方持 RunControl 写许可，已排空所有执行者；`entries` 之外没有
    /// 会被执行的 Executable 句柄。
    pub(super) unsafe fn release_address_space(&mut self) -> io::Result<bool> {
        let flushed = if !self.is_empty() {
            self.clear_entries();
            // SAFETY: 沿用 `release_address_space` 前提：已排空全部执行者。
            unsafe { self.arena.rewind_releasing_leaves(self.reusable) }?;
            self.arena_epoch += 1;
            true
        } else {
            // SAFETY: 沿用 `release_address_space` 前提：已排空全部执行者。
            unsafe { self.tables.reset() }?;
            false
        };
        self.rewritten.clear();
        self.deopt_pcs.clear();
        self.tso_unaligned_pcs.clear();
        self.mixed_hits.clear();
        self.x64_features.store(0, Ordering::Release);
        Ok(flushed)
    }

    fn clear_entries(&mut self) {
        self.entries.clear();
        self.retired.clear();
        self.retired.shrink_to_fit();
        self.readers.clear();
        self.admitted.clear();
    }

    pub(super) fn target_for(&self, isa: Isa) -> Target {
        match isa {
            Isa::A64 => self.target,
            Isa::X64 | Isa::X86 => self.x64_target,
        }
    }

    /// 按执行映像的配置选择 x64 编译条件，其中包括 INT3 产物折叠条目所在的直接调用
    /// 缓存地址。配置在一个地址空间内不变；executor 复用给配置不同的地址空间时撤销
    /// 全部 x64 产物。归还地址空间时的整窗口清扫已撤下它们的原生准入，跳转表里没有
    /// 按旧配置编译的入口。
    pub(super) fn select_x64(&mut self, config: &ExecutionConfig) -> io::Result<()> {
        let nan_mode = config.nan_mode().map_err(|mode| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid nan_mode={mode}"),
            )
        })?;
        let round_mode = config.round_mode().map_err(|mode| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid round_mode={mode}"),
            )
        })?;
        let tso_mode = config.tso_mode().map_err(|mode| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid tso_mode={mode}"),
            )
        })?;
        if config.cpu_features & !asl_abi_shim::EXECUTION_CPU_FEATURES_MASK != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid cpu_features={:#x}", config.cpu_features),
            ));
        }
        let target = self
            .target
            .with_x64_fast_nan(matches!(nan_mode, ExecutionNanMode::Native))
            .with_x64_fast_round(match round_mode {
                ExecutionRoundMode::Precise => X64FastRound::Precise,
                ExecutionRoundMode::Native => X64FastRound::Native,
                ExecutionRoundMode::IntegerToFloat => X64FastRound::IntegerToFloat,
            })
            .with_x64_tso(match tso_mode {
                ExecutionTsoMode::Relaxed => X64TsoMode::Relaxed,
                ExecutionTsoMode::StoreRelease => X64TsoMode::StoreRelease,
                ExecutionTsoMode::ScalarTso => X64TsoMode::ScalarTso,
                ExecutionTsoMode::Full => X64TsoMode::Full,
            })
            .with_x64_cpu_features(config.cpu_features);
        if target == self.x64_target
            && config.bridge_cache == self.bridge_cache
            && config.native_code_bitmap == self.native_code_bitmap
            && config.native_code_va_limit == self.native_code_va_limit
        {
            return Ok(());
        }
        let stale: Vec<_> = self
            .entries
            .extract_if(.., |&(_, isa), _| isa.is_x86_family())
            .collect();
        let base_target = self.target;
        self.arena.withdraw_batch(
            stale.iter().map(|((entry, isa), code)| {
                (*isa, *entry, Self::admit_entry_for(base_target, code))
            }),
        );
        for ((entry, isa), code) in stale {
            self.admitted.remove(&(entry, isa));
            self.retired.push(code);
        }
        self.x64_target = target;
        self.bridge_cache = config.bridge_cache;
        self.native_code_bitmap = config.native_code_bitmap;
        self.native_code_va_limit = config.native_code_va_limit;
        self.synchronized()
    }

    pub(super) fn bridge_cache(&self) -> u64 {
        self.bridge_cache
    }

    pub(super) fn get(&self, pc: u64, isa: Isa) -> Option<Arc<Executable>> {
        self.entries.get(&(pc, isa)).cloned()
    }

    pub(super) fn fetch(&self) -> Arc<Executable> {
        Arc::clone(&self.fetch)
    }

    pub(super) fn tables(&self) -> Arc<JumpTables> {
        Arc::clone(&self.tables)
    }

    pub(super) fn admissions(&self) -> Admissions {
        self.arena.admissions()
    }

    /// 调用方已验证实际 EXEC/Source；目标由 entries 或 retired 持有到 writer
    /// 排空。不可衔接的产物不进跳转表，每次都从 Rust 入场核对。
    pub(super) fn admit_native(&mut self, executable: &Arc<Executable>) -> io::Result<()> {
        let entry = self.admit_entry(executable);
        if entry == 0 {
            return Ok(());
        }
        let key = (executable.entry(), executable.isa());
        self.arena.admit(key.1, key.0, entry)?;
        self.admitted.insert(key);
        Ok(())
    }

    /// 跳转表仍指向该产物：自准入以来没有撤销或撤下准入的事件，入场不必再核对。
    pub(super) fn is_admitted(&self, executable: &Executable) -> bool {
        let entry = self.admit_entry(executable);
        entry != 0 && self.tables.get(executable.isa(), executable.entry()) == entry
    }

    pub(super) fn translator(&self) -> Translator {
        self.translator.clone()
    }

    /// 持久缓存池按实际 `Target` 分组隔离；折叠了 guest 数据、含局部 Soft-MMU / 非对齐 TSO
    /// 去优化 PC 或位于改写页上的产物不进持久缓存。
    pub(super) fn persistent(&self, source: &Source, target: Target) -> bool {
        target == self.target_for(source.isa())
            && !self.rewritten_source(source)
            && source.reads().is_empty()
            && self.soft_mmu_plan(source).is_none()
            && self.tso_unaligned_plan(source).is_none()
    }

    /// 同一入口已有的产物：来源相同时复用；来源已变的须先在写许可下撤销。
    fn published(
        &self,
        entry: u64,
        source: &Source,
        deferred: &[u64],
    ) -> io::Result<Option<Arc<Executable>>> {
        match self.entries.get(&(entry, source.isa())) {
            None => Ok(None),
            Some(code) if code.source_matches(source) && code.deferred() == deferred => {
                Ok(Some(Arc::clone(code)))
            }
            Some(_) => Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "changed source entry must retire under the writer before publication",
            )),
        }
    }

    pub(super) fn publish_prepared(&mut self, prepared: Prepared) -> io::Result<Arc<Executable>> {
        let executable = match prepared.body {
            PreparedBody::Cached(package) => {
                if let Some(code) =
                    self.published(package.entry, &package.source, &package.deferred)?
                {
                    return Ok(code);
                }
                #[cfg(any(test, feature = "emission"))]
                crate::runtime::emission::capture_cached(&package);
                self.arena.publish_materialized(&package)?
            }
            PreparedBody::Compiled {
                artifact,
                recovery,
                store,
            } => {
                if let Some(code) =
                    self.published(artifact.entry(), artifact.source(), artifact.deferred())?
                {
                    return Ok(code);
                }
                #[cfg(any(test, feature = "emission"))]
                crate::runtime::emission::capture(&artifact);
                let executable = self.arena.publish_encoded(&artifact, &recovery)?;
                // 锁外准备的产物只按入口页判断过改写与 TSO 非对齐去优化，来源的其余页在这里核对。
                if let Some((cache, key, fast_key)) = store
                    && !self.rewritten_source(artifact.source())
                    && self.tso_unaligned_plan(artifact.source()).is_none()
                {
                    let source = artifact.source().clone();
                    let instruction_count = artifact.instruction_count();
                    if let Some(package) = CachedPackage::from_compiled(artifact, recovery) {
                        cache.store(key, fast_key, &source, instruction_count, package);
                    }
                }
                executable
            }
        };
        #[cfg(any(test, feature = "emission"))]
        crate::runtime::emission::capture_published(&executable);
        let features = u32::from(executable.x64_features());
        if features != 0 {
            self.x64_features.fetch_or(features, Ordering::Release);
        }
        let entry = executable.entry();
        let isa = executable.isa();
        for segment in executable.source_reads() {
            let first = segment.start() / AddressSpace::PAGE_SIZE;
            let last = (segment.end() - 1) / AddressSpace::PAGE_SIZE;
            self.readers
                .extend((first..=last).map(|page| (page * AddressSpace::PAGE_SIZE, entry, isa)));
        }
        self.entries.insert((entry, isa), Arc::clone(&executable));
        Ok(executable)
    }

    /// 入口页是否曾因来源失效撤销过产物；见 `rewritten`。
    pub(super) fn rewritten_page(&self, pc: u64) -> bool {
        self.rewritten
            .contains(&(pc / AddressSpace::PAGE_SIZE * AddressSpace::PAGE_SIZE))
    }

    pub(super) fn has_rewritten_source(&self, source: &Source) -> bool {
        self.rewritten_source(source)
    }

    /// 只执行一次的产物：不进目录、不准入跳转表，也不写持久缓存。保留到
    /// 下一次排空，使代码区登记表中的产物始终存活。
    pub(super) fn publish_transient(&mut self, source: Source) -> io::Result<Arc<Executable>> {
        let target = self.target_for(source.isa());
        let mode = if self.subpage_mode {
            SoftMmuMode::SingleStep
        } else {
            SoftMmuMode::Direct
        };
        let artifact = Compiler::compile_with(source, target, mode).map_err(io::Error::other)?;
        let executable = self.arena.publish(&artifact)?;
        let features = u32::from(executable.x64_features());
        if features != 0 {
            self.x64_features.fetch_or(features, Ordering::Release);
        }
        self.retired.push(Arc::clone(&executable));
        Ok(executable)
    }
}

/// 取得产物：持久缓存命中或新编译。结果只取决于 Block 与编译条件，不读 Code 的
/// 状态，执行线程在 Code 锁外调用；其他线程的入场与发布不必等在编译后面。
#[derive(Clone)]
pub(super) struct Translator {
    pool: Arc<CachePool>,
}

enum PreparedBody {
    Compiled {
        artifact: Artifact,
        recovery: Box<[u8]>,
        /// 新编译且可写入持久缓存时的目标缓存实例、精确键与预扫描快速键。
        store: Option<(Arc<Cache>, u128, u64)>,
    },
    Cached(MaterializedPackage),
}

/// 已取得、恢复表已编码（或命中零解码缓存）、尚未发布的产物。
pub(super) struct Prepared {
    body: PreparedBody,
}

impl Prepared {
    pub(super) fn source(&self) -> &Source {
        match &self.body {
            PreparedBody::Compiled { artifact, .. } => artifact.source(),
            PreparedBody::Cached(package) => &package.source,
        }
    }

    pub(super) fn needs_atomic_sync(&self) -> bool {
        match &self.body {
            PreparedBody::Compiled { artifact, .. } => artifact.needs_atomic_sync(),
            PreparedBody::Cached(_) => false,
        }
    }
}

impl Translator {
    /// `Block::scan` 前置快速查询：按 `target` 选定缓存池实例，在无锁共享 `mmap` 表探测并精确校验源码字节。
    pub(super) fn try_fast_cached(
        &self,
        target: Target,
        isa: Isa,
        entry: u64,
        fast_key: u64,
        read_segments: impl FnMut(&[(i64, u32)]) -> Option<Source>,
    ) -> Option<Prepared> {
        let cache = self.pool.cache_for(target)?;
        let package = cache.candidate_fast(isa, entry, fast_key, read_segments)?;
        Some(Prepared {
            body: PreparedBody::Cached(package),
        })
    }

    #[cfg(test)]
    pub(super) fn translate(
        &self,
        block: Block,
        target: Target,
        persistent: bool,
    ) -> io::Result<Prepared> {
        self.translate_with_mode(block, target, persistent, SoftMmuMode::Direct)
    }

    pub(super) fn translate_with_mode(
        &self,
        block: Block,
        target: Target,
        persistent: bool,
        mode: SoftMmuMode<'_>,
    ) -> io::Result<Prepared> {
        let source = block.source();
        if source.end() - source.start() > MAX_SOURCE_BYTES as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Hosted source exceeds its compilation span budget",
            ));
        }
        let persistent = persistent
            && mode.is_direct()
            && Cache::holds(block.instructions().len())
            && source.execution_entry().is_none()
            && source.reads().is_empty();
        // 始终基于反汇编后的真实 Source 字节计算 fast_key，避免短于 FAST_PREFIX_BYTES 的块
        // 把块尾后的相邻字节混入持久缓存键而导致未命中或重复写槽。
        let store = persistent
            .then(|| self.pool.cache_for(target))
            .flatten()
            .map(|cache| {
                let exact = Cache::key(block.entry(), source, block.deferred());
                let fast = Cache::fast_key_for_source(block.entry(), source);
                (cache, exact, fast)
            });
        if let Some((cache, key, fast)) = &store
            && let Some(package) =
                cache.candidate(*key, *fast, block.entry(), source, block.deferred())
        {
            return Ok(Prepared {
                body: PreparedBody::Cached(package),
            });
        }
        let artifact =
            Compiler::compile_block_with(block, target, mode).map_err(io::Error::other)?;
        let recovery = artifact.encode_recovery().map_err(io::Error::other)?;
        Ok(Prepared {
            body: PreparedBody::Compiled {
                artifact,
                recovery,
                store,
            },
        })
    }
}

#[cfg(test)]
pub(super) mod tests;
