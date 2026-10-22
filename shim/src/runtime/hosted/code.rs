mod coherence;

use crate::{
    backend::Compiler,
    frontend::{self, DecodeError},
    ir::{BarrierOp, CacheOp, Operation},
    runtime::{Arena, Executable, memory::AddressSpace},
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
        Ok(Self {
            target,
            arena,
            entries: BTreeMap::new(),
            fetch,
            revision: 0,
        })
    }

    pub(super) fn get(&self, pc: u64) -> Option<Arc<Executable>> {
        self.entries.get(&pc).cloned()
    }

    pub(super) fn fetch(&self) -> Arc<Executable> {
        Arc::clone(&self.fetch)
    }

    pub(super) fn publish(&mut self, source: Source) -> io::Result<Arc<Executable>> {
        if source.start() / AddressSpace::PAGE_SIZE != (source.end() - 1) / AddressSpace::PAGE_SIZE
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Hosted source crosses a guest page",
            ));
        }
        if let Some(code) = self.entries.get(&source.start())
            && code.artifact().source() == &source
        {
            return Ok(Arc::clone(code));
        }
        let artifact = Compiler::compile(source, self.target).map_err(io::Error::other)?;
        #[cfg(test)]
        crate::runtime::tests::capture(&artifact);
        let executable = Arc::new(self.arena.publish(Arc::new(artifact))?);
        self.entries.insert(
            executable.artifact().source().start(),
            Arc::clone(&executable),
        );
        Ok(executable)
    }

    /// 不因预读到下一条非法/未实现指令而拒绝已经可执行的前缀。
    /// 无条件出口结束扫描，保留块内条件回边；不跨本次取得的实际字节。
    pub(super) fn source(pc: u64, bytes: &[u8], target: Target) -> Result<Source, DecodeError> {
        let mut length = 0;
        while length < bytes.len() {
            let instruction = match frontend::decode(
                Isa::A64,
                &bytes[length..],
                pc + length as u64,
                target.guest_a64(),
            ) {
                Ok(instruction) => instruction,
                Err(error) if length == 0 => return Err(error),
                Err(_) => break,
            };
            length += usize::from(instruction.length);
            if matches!(
                instruction.operation,
                Operation::Exit {
                    condition: None,
                    ..
                } | Operation::Cache {
                    kind: CacheOp::InvalidateInstruction,
                    ..
                } | Operation::Barrier {
                    kind: BarrierOp::Isb,
                    ..
                }
            ) {
                break;
            }
        }
        if length == 0 {
            return Err(DecodeError::Truncated { isa: Isa::A64, pc });
        }
        Ok(Source::new(Isa::A64, pc, &bytes[..length]).expect("aligned bounded A64 source"))
    }
}

#[cfg(test)]
mod tests;
