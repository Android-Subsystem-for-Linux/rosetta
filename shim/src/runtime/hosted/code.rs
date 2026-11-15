mod coherence;

use crate::{
    backend::Compiler,
    execution::ExecutionConfig,
    frontend::{Block, MAX_SOURCE_BYTES},
    runtime::{Arena, Cache, Executable, JumpTables, memory::AddressSpace},
    source::{Isa, Source},
    target::Target,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::Arc,
};

/// 按实际字节复用产物的目录；`entries` 是原生目标唯一的强所有者。
pub(super) struct Code {
    /// attach 时的编译条件，x64 浮点规则为默认值；持久缓存按它分组。
    pub target: Target,
    /// 当前地址空间的 x64 编译条件：`target` 加执行映像配置的浮点规则，见 [`Self::select_x64`]。
    x64_target: Target,
    /// 执行映像配置的直接调用缓存地址；x64 INT3 产物按其中的条目折叠，见 [`Self::select_x64`]。
    bridge_cache: u64,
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
    fetch: Arc<Executable>,
    /// 常驻取码探针之后的 Arena 位置；整体回收退回到这里。
    reusable: usize,
    tables: Arc<JumpTables>,
    cache: Cache,
    #[cfg(test)]
    test_dir: Option<std::path::PathBuf>,
    revision: u64,
}

impl Code {
    /// 每个 Hosted 实例的代码区预算。
    pub(super) const ARENA_BYTES: usize = 64 * 1024 * 1024;

    pub(super) fn new(
        target: Target,
        arena_bytes: usize,
        data_dir: std::path::PathBuf,
    ) -> io::Result<Self> {
        let tables = Arc::new(JumpTables::new()?);
        let mut arena = Arena::linked(arena_bytes, Arc::clone(&tables))?;
        // 仅供 process_vm_readv 的首字节真实故障冷回退：LDR W0,[X0]。
        // 使用同一执行端的精确恢复，不临时替换 handler 或跨 Rust 栈跳转。
        let source = Source::new(Isa::A64, 0, 0xb940_0000u32.to_le_bytes().as_slice())
            .expect("one A64 load");
        let fetch = Compiler::compile(source, target).map_err(io::Error::other)?;
        #[cfg(any(test, feature = "emission"))]
        crate::runtime::emission::capture(&fetch);
        let fetch = arena.publish_unlinked(Arc::new(fetch))?;
        let cache = Cache::start(data_dir.clone(), target)?;
        Ok(Self {
            target,
            x64_target: target,
            bridge_cache: 0,
            reusable: arena.used(),
            arena,
            entries: BTreeMap::new(),
            retired: Vec::new(),
            rewritten: BTreeSet::new(),
            readers: BTreeSet::new(),
            fetch,
            tables,
            cache,
            #[cfg(test)]
            test_dir: None,
            revision: 0,
        })
    }

    #[cfg(test)]
    fn new_test(
        target: Target,
        arena_bytes: usize,
        data_dir: std::path::PathBuf,
    ) -> io::Result<Self> {
        let mut code = Self::new(target, arena_bytes, data_dir.clone())?;
        code.test_dir = Some(data_dir);
        Ok(code)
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
        self.entries.clear();
        self.retired.clear();
        self.readers.clear();
        // 跳转表随之清空；新代码覆盖旧地址，每个执行线程重新入场时先执行 ISB。
        unsafe { self.arena.rewind(self.reusable) }
    }

    fn target_for(&self, isa: Isa) -> Target {
        match isa {
            Isa::A64 => self.target,
            Isa::X64 => self.x64_target,
        }
    }

    /// 按执行映像的配置选择 x64 编译条件，其中包括 INT3 产物折叠条目所在的直接调用
    /// 缓存地址。配置在一个地址空间内不变；executor 复用给配置不同的地址空间时撤销
    /// 全部 x64 产物。归还地址空间时的整窗口清扫已撤下它们的原生准入，跳转表里没有
    /// 按旧配置编译的入口。
    pub(super) fn select_x64(&mut self, config: ExecutionConfig) -> io::Result<()> {
        let target = config.target(self.target);
        if target == self.x64_target && config.bridge_cache == self.bridge_cache {
            return Ok(());
        }
        let stale: Vec<_> = self
            .entries
            .extract_if(.., |&(_, isa), _| isa == Isa::X64)
            .collect();
        for ((entry, isa), code) in stale {
            self.arena.withdraw(isa, entry, code.native_entry());
            self.retired.push(code);
        }
        self.x64_target = target;
        self.bridge_cache = config.bridge_cache;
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

    /// 调用方已验证实际 EXEC/Source；目标由 entries 或 retired 持有到 writer
    /// 排空。不可衔接的产物不进跳转表，每次都从 Rust 入场核对。
    pub(super) fn admit_native(&mut self, executable: &Arc<Executable>) -> io::Result<()> {
        let entry = executable.native_entry();
        if entry == 0 {
            return Ok(());
        }
        let artifact = executable.artifact();
        self.arena
            .admit(artifact.source().isa(), artifact.entry(), entry)
    }

    /// 跳转表仍指向该产物：自准入以来没有撤销或撤下准入的事件，入场不必再核对。
    pub(super) fn is_admitted(&self, executable: &Executable) -> bool {
        let entry = executable.native_entry();
        let artifact = executable.artifact();
        entry != 0 && self.tables.get(artifact.source().isa(), artifact.entry()) == entry
    }

    pub(super) fn publish(&mut self, block: Block) -> io::Result<Arc<Executable>> {
        let source = block.source();
        let isa = source.isa();
        if source.end() - source.start() > MAX_SOURCE_BYTES as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Hosted source exceeds its compilation span budget",
            ));
        }
        if let Some(code) = self.entries.get(&(block.entry(), isa)) {
            if code.artifact().source() == source && code.artifact().deferred() == block.deferred()
            {
                return Ok(Arc::clone(code));
            }
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "changed source entry must retire under the writer before publication",
            ));
        }
        let deferred = block.deferred();
        let target = self.target_for(isa);
        // 持久缓存只有 attach 编译条件这一组；非默认 Box64 选项下的 x64 产物与折叠了
        // guest 数据的产物不进缓存。
        let persistent =
            target == self.target && !self.rewritten_source(source) && source.reads().is_empty();
        let artifact = if let Some(artifact) = persistent
            .then(|| self.cache.candidate(block.entry(), source, deferred))
            .flatten()
        {
            artifact
        } else {
            let artifact =
                Arc::new(Compiler::compile_block(block, target).map_err(io::Error::other)?);
            if persistent {
                self.cache.store(Arc::clone(&artifact));
            }
            artifact
        };
        #[cfg(any(test, feature = "emission"))]
        crate::runtime::emission::capture(&artifact);
        let executable = self.arena.publish(artifact)?;
        #[cfg(any(test, feature = "emission"))]
        crate::runtime::emission::capture_published(&executable);
        let entry = executable.artifact().entry();
        for segment in executable.artifact().source().reads().segments() {
            let first = segment.start() / AddressSpace::PAGE_SIZE;
            let last = (segment.end() - 1) / AddressSpace::PAGE_SIZE;
            self.readers
                .extend((first..=last).map(|page| (page * AddressSpace::PAGE_SIZE, entry, isa)));
        }
        self.entries.insert((entry, isa), Arc::clone(&executable));
        Ok(executable)
    }

    /// 只执行一次的产物：不进目录、不准入跳转表，也不写持久缓存。保留到
    /// 下一次排空，使代码区登记表中的产物始终存活。
    pub(super) fn publish_transient(&mut self, source: Source) -> io::Result<Arc<Executable>> {
        let target = self.target_for(source.isa());
        let artifact = Compiler::compile(source, target).map_err(io::Error::other)?;
        let executable = self.arena.publish(Arc::new(artifact))?;
        self.retired.push(Arc::clone(&executable));
        Ok(executable)
    }
}

#[cfg(test)]
fn test_data_dir() -> std::path::PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    std::env::temp_dir().join(format!(
        "shim-code-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

#[cfg(test)]
impl Drop for Code {
    fn drop(&mut self) {
        if let Some(path) = self.test_dir.take() {
            self.cache.flush();
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
