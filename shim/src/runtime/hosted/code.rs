mod coherence;
#[cfg(test)]
pub(super) mod observation;

use crate::{
    backend::Compiler,
    frontend::{Block, MAX_SOURCE_BYTES},
    runtime::{Arena, Executable, NativeCache},
    source::{Isa, Source},
    target::Target,
};
use std::{collections::BTreeMap, io, sync::Arc};

/// 当前阶段按实际字节复用产物；尚无写监视，不能跳过每次入场前的源码读取。
pub(super) struct Code {
    pub target: Target,
    arena: Arena,
    entries: BTreeMap<u64, Arc<Executable>>,
    fetch: Arc<Executable>,
    native: Arc<NativeCache>,
    revision: u64,
}

impl Code {
    pub(super) fn new(target: Target) -> io::Result<Self> {
        let mut arena = Arena::new(64 * 1024 * 1024)?;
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
            arena,
            entries: BTreeMap::new(),
            fetch,
            native,
            revision: 0,
        })
    }

    pub(super) fn get(&self, pc: u64) -> Option<Arc<Executable>> {
        self.entries.get(&pc).cloned()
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
        if source.end() - source.start() > MAX_SOURCE_BYTES as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Hosted source exceeds its compilation span budget",
            ));
        }
        if let Some(code) = self.entries.get(&block.entry()) {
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
        self.entries
            .insert(executable.artifact().entry(), Arc::clone(&executable));
        self.native.record_publication();
        Ok(executable)
    }
}

#[cfg(test)]
mod tests;
