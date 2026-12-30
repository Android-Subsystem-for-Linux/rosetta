mod compile;
mod fault;
mod fold;

use super::super::code::{Prepared, TranslateError};
use super::*;
use crate::{
    backend::{Artifact, CompileError, Compiler},
    frontend::{Block, DecodeError, MAX_SOURCE_BYTES, Scan},
    runtime::{
        Cache, Executable, ExecutionThread, Fault, JumpTables, Stop, cache::FAST_PREFIX_BYTES,
    },
    soft_mmu::SoftMmuMode,
    source::{Isa, Source},
};
use compile::SingleStep;
pub(in crate::runtime::hosted) use compile::SingleStepArtifact;
use fault::FetchFaultOutcome;
use fold::FoldOutcome;
use std::ops::Range;

/// 取得来源前在 Code 锁内记下的编译条件；revision 变化说明其间有失效事件，编译结果作废。
struct Conditions {
    /// attach 时的编译条件，决定取码使用的 A64 特性。
    target: Target,
    /// 本 ISA 的编译条件。
    compile: Target,
    revision: u64,
    /// 可以查询持久缓存：入口页既未改写也无局部 Soft-MMU / 非对齐 TSO 去优化 PC。
    persistent: bool,
}

enum Admitted {
    Ready(Arc<Executable>),
    Missing,
    WatchSuspend(Vec<Range<u64>>),
    EnableAtomicSync,
}

enum InitialSource {
    Source(Source),
    Event(Stop),
    NeedsEviction,
}

pub(in crate::runtime::hosted) enum Entry {
    Code(Arc<Executable>, u64, Arc<JumpTables>),
    Event(Stop),
    Retry,
    /// 代码区满额：携带发现满额时的回收代际，在写许可下合并同代回收后重试。
    Full(u64),
    /// 16 KiB 宿主需在 `RunControl::suspend()` 下对 `Uniform`/`M1` 页施加写监视。
    WatchSuspend(Vec<Range<u64>>),
    /// 16 KiB 宿主需在 `RunControl::suspend()` 下淘汰冷 `AliasPool` 槽位后重试。
    EvictAliasPool,
    /// 首次发布需要 `AtomicBegin` 的产物前，需在 `RunControl::suspend()` 下排空并全局启用 `atomic_sync`。
    EnableAtomicSync,
}

enum PreparedOrBlock {
    Prepared(Prepared),
    Unsupported,
    Fold(Block),
}

impl State {
    /// `written` 是写故障后待重试的 store 将写入的页。重试必须在该页可写时执行，
    /// 且 store 之后的指令要按写入后的字节译码：入口在该页上或现有产物依赖
    /// 该页时，只按当前字节译这一条执行。否则走普通入口；新编译的产物若仍
    /// 依赖该页，会再次写故障并在目录中命中上一种情况。
    pub(in crate::runtime::hosted) fn entry(
        &self,
        execution: &mut ExecutionThread,
        pc: u64,
        isa: Isa,
        written: Option<u64>,
    ) -> io::Result<Entry> {
        if isa == Isa::A64 && !pc.is_multiple_of(4) {
            return Ok(Entry::Event(Stop::Fault(Fault::software(
                libc::SIGBUS,
                libc::BUS_ADRALN,
                pc,
            ))));
        }
        // 映射和产物统一按 AS→Code 取锁。实际入口权限与依赖前部是两件事。
        let space = self.space.lock().expect("hosted address space poisoned");
        if isa == Isa::X64 && space.is_native_code(pc)? {
            return Ok(Entry::Event(Stop::Boundary(
                crate::ir::ExitKind::ExecutionNativeTarget,
            )));
        }
        let base = space.window_base()?;
        let mapping = space.mapping(pc)?;
        if mapping
            .as_ref()
            .is_none_or(|mapping| mapping.protection & libc::PROT_EXEC == 0)
        {
            return Ok(Entry::Event(Stop::Fault(Self::unmapped_instruction(
                pc,
                mapping.is_some(),
            ))));
        }
        let mut space = space;
        let mut code = self.code.lock().expect("hosted code poisoned");
        let page = pc / AddressSpace::PAGE_SIZE * AddressSpace::PAGE_SIZE;
        if let Some(written) = written
            && let Some(entry) =
                self.try_written_single_step(&space, &mut code, pc, isa, written, base)?
        {
            return Ok(entry);
        }
        match Self::admitted(&mut space, &mut code, pc, isa)? {
            Admitted::Ready(current) => return Ok(Entry::Code(current, base, code.tables())),
            Admitted::WatchSuspend(ranges) => return Ok(Entry::WatchSuspend(ranges)),
            Admitted::EnableAtomicSync => return Ok(Entry::EnableAtomicSync),
            Admitted::Missing => {}
        }
        let compile = code.target_for(isa);
        let conditions = Conditions {
            target: code.target,
            compile,
            revision: code.revision(),
            persistent: !code.rewritten_page(pc)
                && !code.has_deopt_in_page(page)
                && !code.has_tso_unaligned_in_page(page),
        };
        drop(code);
        if let Some(key) = Self::prescan_fast_key(&space, pc, page, isa, &conditions)? {
            drop(space);
            if let Some(entry) = self.try_fast_cached_entry(isa, pc, key, &conditions, base)? {
                return Ok(entry);
            }
            space = self.space.lock().expect("hosted address space poisoned");
        }
        let source = match self.initial_source(execution, space, pc, isa)? {
            InitialSource::Source(source) => source,
            InitialSource::Event(stop) => return Ok(Entry::Event(stop)),
            InitialSource::NeedsEviction => return Ok(Entry::EvictAliasPool),
        };
        self.compile_source(source, pc, &conditions, base)
    }

    /// 预扫描入口前缀并生成快速探测键；若不满足持久缓存条件、命中执行映像或可能进入折叠路径则返回 `None`。
    fn prescan_fast_key(
        space: &AddressSpace,
        pc: u64,
        page: u64,
        isa: Isa,
        conditions: &Conditions,
    ) -> io::Result<Option<u64>> {
        if !conditions.persistent || space.is_execution_mapping(pc)? {
            return Ok(None);
        }
        let page_rem = (page + AddressSpace::PAGE_SIZE - pc) as usize;
        let want = FAST_PREFIX_BYTES.min(page_rem);
        let mut prefix = [0u8; FAST_PREFIX_BYTES];
        let Ok(mut got) = space.read_code_into(pc, &mut prefix[..want]) else {
            return Ok(None);
        };
        if isa == Isa::A64 {
            got &= !3;
        }
        let min_bytes = if isa == Isa::A64 { 4 } else { 1 };
        if got < min_bytes {
            return Ok(None);
        }
        let slice = &prefix[..got];
        if Self::may_fold_prefix(isa, slice) {
            return Ok(None);
        }
        Ok(Some(Cache::fast_key(isa, pc, slice)))
    }

    /// 跳过可能进入折叠路径的入口前缀（A64 `ADRP x16` PLT 桩、x64 `INT3`/`JMP/CALL [m64]`/`ENDBR64`、
    /// x86 `JMP/CALL [m32]`/`ENDBR32`）。
    fn may_fold_prefix(isa: Isa, prefix: &[u8]) -> bool {
        const ENDBR64: [u8; 4] = [0xf3, 0x0f, 0x1e, 0xfa];
        const ENDBR32: [u8; 4] = [0xf3, 0x0f, 0x1e, 0xfb];
        match isa {
            Isa::A64 => {
                prefix.len() >= 4
                    && (u32::from_le_bytes(prefix[..4].try_into().expect("four byte A64 word"))
                        & 0x9f00_001f)
                        == 0x9000_0010
            }
            Isa::X64 => match prefix.first().copied() {
                Some(0xcc | 0xff) => true,
                Some(b) if (b & 0xf0) == 0x40 => prefix.get(1) == Some(&0xff),
                Some(0xf3) => prefix.starts_with(&ENDBR64) || ENDBR64.starts_with(prefix),
                _ => false,
            },
            Isa::X86 => match prefix.first().copied() {
                Some(0xff) => true,
                Some(0xf3) => prefix.starts_with(&ENDBR32) || ENDBR32.starts_with(prefix),
                _ => false,
            },
        }
    }

    fn read_candidate_segments(
        space: &AddressSpace,
        entry: u64,
        isa: Isa,
        specs: &[(i64, u32)],
    ) -> Option<Source> {
        if specs.is_empty() {
            return None;
        }
        let mut segments = Vec::with_capacity(specs.len());
        let mut min_start = u64::MAX;
        let mut max_end = 0u64;
        for &(delta, len) in specs {
            if len == 0 {
                return None;
            }
            let start = entry.checked_add_signed(delta)?;
            let end = start.checked_add(u64::from(len))?;
            min_start = min_start.min(start);
            max_end = max_end.max(end);
            if max_end - min_start > MAX_SOURCE_BYTES as u64 {
                return None;
            }
            let first_page = start / AddressSpace::PAGE_SIZE * AddressSpace::PAGE_SIZE;
            let last_page = (end - 1) / AddressSpace::PAGE_SIZE * AddressSpace::PAGE_SIZE;
            let mut p = first_page;
            loop {
                if space.is_execution_mapping(p).ok()?
                    || (isa == Isa::X64 && space.is_native_code(p).ok()?)
                {
                    return None;
                }
                if p == last_page {
                    break;
                }
                p = p.checked_add(AddressSpace::PAGE_SIZE)?;
            }
            let bytes = space.read_code(start, len as usize).ok()?;
            if bytes.len() != len as usize {
                return None;
            }
            segments.push((start, Arc::from(bytes)));
        }
        Source::from_segments(isa, segments).ok()
    }

    fn try_fast_cached_entry(
        &self,
        isa: Isa,
        pc: u64,
        fast_key: u64,
        conditions: &Conditions,
        base: u64,
    ) -> io::Result<Option<Entry>> {
        let Some(prepared) =
            self.translator
                .try_fast_cached(conditions.compile, isa, pc, fast_key, |specs| {
                    let space = self.space.lock().expect("hosted address space poisoned");
                    Self::read_candidate_segments(&space, pc, isa, specs)
                })
        else {
            return Ok(None);
        };
        let mut space = self.space.lock().expect("hosted address space poisoned");
        let mut code = self.code.lock().expect("hosted code poisoned");
        if code.revision() != conditions.revision {
            return Ok(Some(Entry::Retry));
        }
        match Self::admitted(&mut space, &mut code, pc, isa)? {
            Admitted::Ready(current) => {
                return Ok(Some(Entry::Code(current, base, code.tables())));
            }
            Admitted::WatchSuspend(ranges) => return Ok(Some(Entry::WatchSuspend(ranges))),
            Admitted::EnableAtomicSync => return Ok(Some(Entry::EnableAtomicSync)),
            Admitted::Missing => {}
        }
        if code.has_rewritten_source(prepared.source())
            || code.soft_mmu_plan(prepared.source()).is_some()
            || code.tso_unaligned_plan(prepared.source()).is_some()
        {
            return Ok(None);
        }
        Self::finish_publish(space, code, prepared, base).map(Some)
    }

    fn finish_publish(
        mut space: std::sync::MutexGuard<'_, AddressSpace>,
        mut code: std::sync::MutexGuard<'_, Code>,
        prepared: Prepared,
        base: u64,
    ) -> io::Result<Entry> {
        if prepared.needs_atomic_sync() && !crate::runtime::atomic_sync::is_enabled() {
            return Ok(Entry::EnableAtomicSync);
        }
        let isa = prepared.source().isa();
        if isa.watches_code_writes() {
            let suspend_ranges: Vec<Range<u64>> = prepared
                .source()
                .segments()
                .iter()
                .map(|segment| segment.start()..segment.end())
                .filter(|range| space.needs_watch_suspend(range.clone()))
                .collect();
            if !suspend_ranges.is_empty() {
                return Ok(Entry::WatchSuspend(suspend_ranges));
            }
            // 先去掉写权限再核对字节：其后的写入必然故障，此前的写入由核对发现。
            for segment in prepared.source().segments() {
                space.watch_code(segment.start()..segment.end())?;
            }
            let fixup = crate::runtime::signal::Registration::source_fixup();
            let unchanged = prepared.source().segments().iter().all(|segment| {
                space.source_bytes_match_with(segment.start(), segment.bytes(), fixup)
            });
            if !unchanged {
                return Ok(Entry::Retry);
            }
        }
        // permit 已阻止映射编辑；发布不持 AS，Code 发布不再反取 AS。
        drop(space);
        let executable = match code.publish_prepared(prepared) {
            Err(error) if error.kind() == io::ErrorKind::OutOfMemory && !code.is_empty() => {
                return Ok(Entry::Full(code.arena_epoch()));
            }
            result => result?,
        };
        code.admit_native(&executable)?;
        Ok(Entry::Code(executable, base, code.tables()))
    }

    fn initial_source(
        &self,
        execution: &mut ExecutionThread,
        space: std::sync::MutexGuard<'_, AddressSpace>,
        pc: u64,
        isa: Isa,
    ) -> io::Result<InitialSource> {
        if let Some(binding) = space.execution_entry(pc, isa)? {
            // x64 只能经映像入口进入，编译入口前先按映像配置选定 x64 编译条件与直通表，
            // 跳转表里就没有按另一组条件编译的 x64 入口。已准入的入口与当前配置一致，
            // 映像或配置变化时由入场核对撤销并回到这里。
            if let Some(config) = space.execution_config() {
                self.code
                    .lock()
                    .expect("hosted code poisoned")
                    .select_x64(config)?;
                self.set_syscall_map(&config.syscall_map);
                self.set_execution_isa(config.isa);
                self.set_native_code_config(config.native_code_bitmap, config.native_code_va_limit);
            }
            return Ok(InitialSource::Source(
                Source::for_execution_entry(pc, binding).expect("aligned execution entry"),
            ));
        }
        let page = pc / AddressSpace::PAGE_SIZE * AddressSpace::PAGE_SIZE;
        let base = space.window_base()?;
        // 当前页中早于入口的分支目标同样可以组成区域；页边界仍是冷取码边界。
        let bytes = space.read_code(page, AddressSpace::PAGE_SIZE as usize);
        drop(space);
        let bytes = match bytes {
            Ok(bytes) => bytes,
            Err(error) if error.raw_os_error() == Some(libc::EFAULT) => Vec::new(),
            Err(error) => return Err(error),
        };
        let instruction_bytes = if isa == Isa::A64 { 4 } else { 1 };
        let (start, mut bytes) = if bytes.len() >= (pc - page) as usize + instruction_bytes {
            (page, bytes)
        } else {
            // 短读未到真实入口时，只用入口的实际故障探针；不能把它标成页首。
            match self.fetch_fault(execution, pc, base)? {
                FetchFaultOutcome::Bytes(word) => (pc, word),
                FetchFaultOutcome::Stop(stop) => return Ok(InitialSource::Event(stop)),
                FetchFaultOutcome::NeedsEviction => return Ok(InitialSource::NeedsEviction),
            }
        };
        if isa == Isa::A64 {
            bytes.truncate(bytes.len() & !3);
        }
        Ok(InitialSource::Source(
            Source::new(isa, start, bytes).expect("complete guest source prefix"),
        ))
    }

    fn try_written_single_step(
        &self,
        space: &AddressSpace,
        code: &mut Code,
        pc: u64,
        isa: Isa,
        written: u64,
        base: u64,
    ) -> io::Result<Option<Entry>> {
        let page = pc / AddressSpace::PAGE_SIZE * AddressSpace::PAGE_SIZE;
        let touches_written = page == written
            || code.get(pc, isa).is_some_and(|current| {
                Code::depends_on(&current, written..written + AddressSpace::PAGE_SIZE)
            });
        if !touches_written {
            return Ok(None);
        }
        if self.page_table_base != 0 && !crate::runtime::atomic_sync::is_enabled() {
            return Ok(Some(Entry::EnableAtomicSync));
        }
        match Self::single_step(space, code, pc, isa)? {
            SingleStep::Ready(executable) => Ok(Some(Entry::Code(executable, base, code.tables()))),
            SingleStep::Full => Ok(Some(Entry::Full(code.arena_epoch()))),
            SingleStep::Unsupported => Ok(Some(Entry::Event(Stop::Boundary(
                crate::ir::ExitKind::UnsupportedInstruction,
            )))),
            SingleStep::Fallback => Ok(None),
        }
    }

    fn decode_source_block(
        &self,
        source: Source,
        pc: u64,
        target: Target,
    ) -> io::Result<Result<Block, Entry>> {
        match self.source_block(pc, source, target) {
            Ok(Some(block)) => Ok(Ok(block)),
            Ok(None) => Ok(Err(Entry::Retry)),
            Err(compile::Error::Decode(DecodeError::Invalid { pc: at, .. })) if at == pc => {
                Ok(Err(Entry::Event(Stop::Fault(Fault::software(
                    libc::SIGILL,
                    linux_raw_sys::general::ILL_ILLOPC as i32,
                    pc,
                )))))
            }
            Err(compile::Error::Decode(DecodeError::Unsupported {
                isa: err_isa,
                pc: at,
                ..
            })) if err_isa.is_x86_family() && at == pc => Ok(Err(Entry::Event(Stop::Boundary(
                crate::ir::ExitKind::UnsupportedInstruction,
            )))),
            Err(compile::Error::Decode(error)) => {
                Err(io::Error::new(io::ErrorKind::Unsupported, error))
            }
            Err(compile::Error::Read(error)) => Err(error),
        }
    }

    fn compile_source(
        &self,
        source: Source,
        pc: u64,
        conditions: &Conditions,
        base: u64,
    ) -> io::Result<Entry> {
        let isa = source.isa();
        let block = match self.decode_source_block(source, pc, conditions.target)? {
            Ok(block) => block,
            Err(entry) => return Ok(entry),
        };
        // 折叠要在 AS 锁下读取 guest 数据，可能折叠的产物在锁内编译。其余产物只取决于
        // 来源字节与编译条件，在锁外查持久缓存或编译：持锁编译时，其他线程的入场与
        // 发布都会排在它后面。
        let prepared = if Self::may_fold(&block) {
            PreparedOrBlock::Fold(block)
        } else {
            let plans_for = |source: &Source| {
                if self.page_table_base == 0 && !source.isa().is_x86_family() {
                    return (None, None);
                }
                let code = self.code.lock().expect("hosted code poisoned");
                let soft_mmu = (self.page_table_base != 0)
                    .then(|| code.soft_mmu_plan(source))
                    .flatten();
                (soft_mmu, code.tso_unaligned_plan(source))
            };
            match self.translate_with_x86_fallback(
                block,
                conditions.compile,
                conditions.persistent,
                plans_for,
            )? {
                Some(prepared) => PreparedOrBlock::Prepared(prepared),
                None => PreparedOrBlock::Unsupported,
            }
        };
        let mut space = self.space.lock().expect("hosted address space poisoned");
        let mut code = self.code.lock().expect("hosted code poisoned");
        if code.revision() != conditions.revision {
            return Ok(Entry::Retry);
        }
        match Self::admitted(&mut space, &mut code, pc, isa)? {
            Admitted::Ready(current) => return Ok(Entry::Code(current, base, code.tables())),
            Admitted::WatchSuspend(ranges) => return Ok(Entry::WatchSuspend(ranges)),
            Admitted::EnableAtomicSync => return Ok(Entry::EnableAtomicSync),
            Admitted::Missing => {}
        }
        let prepared = match prepared {
            PreparedOrBlock::Prepared(prepared) => prepared,
            PreparedOrBlock::Unsupported => {
                return Ok(Entry::Event(Stop::Boundary(
                    crate::ir::ExitKind::UnsupportedInstruction,
                )));
            }
            PreparedOrBlock::Fold(block) => {
                let block = match Self::fold_checked(&mut space, code.bridge_cache(), block)? {
                    FoldOutcome::Done(block) => block,
                    FoldOutcome::WatchSuspend(ranges) => return Ok(Entry::WatchSuspend(ranges)),
                };
                let target = code.target_for(isa);
                let persistent = code.persistent(block.source(), target);
                match self.translate_with_x86_fallback(block, target, persistent, |source| {
                    (code.soft_mmu_plan(source), code.tso_unaligned_plan(source))
                })? {
                    Some(prepared) => prepared,
                    None => {
                        return Ok(Entry::Event(Stop::Boundary(
                            crate::ir::ExitKind::UnsupportedInstruction,
                        )));
                    }
                }
            }
        };
        Self::finish_publish(space, code, prepared, base)
    }

    /// 目录中的产物仍成立时准入并返回。仍在跳转表中的产物自准入以来没有
    /// 失效事件，直接使用；其余的先对需要写监视的来源页与折叠数据的页去写，再由
    /// validate 核对字节，来源或数据已变的在此撤销，其他线程不必等待。数据页已不能
    /// 折叠（写故障达到预算或不再可写）时同样撤销，按当前字节不折叠地重编。
    fn admitted(
        space: &mut AddressSpace,
        code: &mut Code,
        pc: u64,
        isa: Isa,
    ) -> io::Result<Admitted> {
        let Some(current) = code.get(pc, isa) else {
            return Ok(Admitted::Missing);
        };
        if current.needs_atomic_sync() && !crate::runtime::atomic_sync::is_enabled() {
            return Ok(Admitted::EnableAtomicSync);
        }
        if code.is_admitted(&current) {
            return Ok(Admitted::Ready(current));
        }
        let mut suspend_ranges = Vec::new();
        if isa.watches_code_writes() {
            for (start, bytes) in current.source_segments() {
                let range = start..start + bytes.len() as u64;
                if space.needs_watch_suspend(range.clone()) {
                    suspend_ranges.push(range);
                }
            }
        }
        for segment in current.source_reads() {
            let range = segment.start()..segment.end();
            if space.data_needs_watch_suspend(range.clone())? {
                suspend_ranges.push(range);
            }
        }
        if !suspend_ranges.is_empty() {
            return Ok(Admitted::WatchSuspend(suspend_ranges));
        }
        if isa.watches_code_writes() {
            for (start, bytes) in current.source_segments() {
                space.watch_code(start..start + bytes.len() as u64)?;
            }
        }
        for segment in current.source_reads() {
            if !space.watch_data(segment.start()..segment.end())? {
                code.revoke(pc, isa);
                return Ok(Admitted::Missing);
            }
        }
        // SAFETY: native 已放行同步信号并登记执行线程；permit 与 AS 锁稳定映射。
        let current = unsafe { code.validate(space, pc, isa) };
        if let Some(current) = current {
            code.admit_native(&current)?;
            return Ok(Admitted::Ready(current));
        }
        Ok(Admitted::Missing)
    }
}
