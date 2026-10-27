mod coherence;

use crate::{
    backend::Compiler,
    frontend::{Block, MAX_SOURCE_BYTES},
    runtime::{Arena, Executable, NativeCache},
    source::{Isa, Source},
    target::Target,
};
use std::{collections::BTreeMap, io, sync::Arc};

/// 按实际字节复用产物的目录；`entries` 是原生目标唯一的强所有者。
pub(super) struct Code {
    pub target: Target,
    arena: Arena,
    entries: BTreeMap<(u64, Isa), Arc<Executable>>,
    fetch: Arc<Executable>,
    /// 常驻取码探针之后的 Arena 位置；整体回收退回到这里。
    reusable: usize,
    native: Arc<NativeCache>,
    revision: u64,
}

impl Code {
    /// 每个 Hosted 实例的代码区预算。
    pub(super) const ARENA_BYTES: usize = 64 * 1024 * 1024;

    pub(super) fn new(target: Target, arena_bytes: usize) -> io::Result<Self> {
        let mut arena = Arena::new(arena_bytes)?;
        // 仅供 process_vm_readv 的首字节真实故障冷回退：LDR W0,[X0]。
        // 使用同一执行端的精确恢复，不临时替换 handler 或跨 Rust 栈跳转。
        let source = Source::new(Isa::A64, 0, 0xb940_0000u32.to_le_bytes().as_slice())
            .expect("one A64 load");
        let fetch = Compiler::compile(source, target).map_err(io::Error::other)?;
        #[cfg(test)]
        crate::runtime::tests::capture(&fetch);
        let fetch = Arc::new(arena.publish(Arc::new(fetch))?);
        let native = Arc::new(NativeCache::default());
        native.record_publication();
        Ok(Self {
            target,
            reusable: arena.used(),
            arena,
            entries: BTreeMap::new(),
            fetch,
            native,
            revision: 0,
        })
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
    pub(super) unsafe fn flush(&mut self) {
        self.clear_native();
        self.entries.clear();
        // 新代码覆盖旧地址：发布时的 cache 维护与 epoch 推进让每个消费
        // 线程在执行前 ISB。
        unsafe { self.arena.rewind(self.reusable) };
    }

    pub(super) fn get(&self, pc: u64, isa: Isa) -> Option<Arc<Executable>> {
        self.entries.get(&(pc, isa)).cloned()
    }

    pub(super) fn fetch(&self) -> Arc<Executable> {
        Arc::clone(&self.fetch)
    }

    pub(super) fn native_cache(&self) -> Arc<NativeCache> {
        Arc::clone(&self.native)
    }

    /// 调用方已验证实际 EXEC/Source；目标由本 entries 持有到 writer 排空退休。
    pub(super) fn admit_native(&self, executable: &Arc<Executable>) {
        unsafe { self.native.admit(executable) };
    }

    pub(super) fn clear_native(&self) {
        self.native.clear();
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
        let artifact = Compiler::compile_block(block, self.target).map_err(io::Error::other)?;
        #[cfg(test)]
        crate::runtime::tests::capture(&artifact);
        let executable = Arc::new(self.arena.publish(Arc::new(artifact))?);
        self.entries.insert(
            (executable.artifact().entry(), isa),
            Arc::clone(&executable),
        );
        self.native.record_publication();
        Ok(executable)
    }
}

#[cfg(test)]
pub(super) mod tests;
