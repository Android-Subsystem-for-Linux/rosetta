mod compile;
mod fault;

use super::*;
use crate::{
    frontend::{Block, DecodeError, Scan},
    runtime::{Executable, ExecutionThread, Fault, NativeCache, Stop},
    source::{Isa, Source},
};

pub(super) enum Entry {
    Code(Arc<Executable>, u64, Arc<NativeCache>),
    Event(Stop),
    Retry,
    Changed(u64),
    /// 代码区满额：在写许可下整体回收后重试。
    Full,
}

impl State {
    pub(super) fn entry(
        &self,
        execution: &mut ExecutionThread,
        pc: u64,
        isa: Isa,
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
        let code = self.code.lock().expect("hosted code poisoned");
        if let Some(current) = code.get(pc, isa) {
            // native 已放行同步信号并登记执行线程；permit 与 AS 锁稳定映射。
            return Ok(if unsafe { Code::runnable(&space, &current) } {
                code.admit_native(&current);
                Entry::Code(current, base, code.native_cache())
            } else {
                Entry::Changed(pc)
            });
        }
        let (target, revision) = (code.target, code.revision());
        drop(code);
        // 当前页中早于入口的分支目标同样可以组成区域；页边界仍是冷取码边界。
        let page = pc / AddressSpace::PAGE_SIZE * AddressSpace::PAGE_SIZE;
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
                Ok(word) => (pc, word),
                Err(stop) => return Ok(Entry::Event(stop)),
            }
        };
        if isa == Isa::A64 {
            bytes.truncate(bytes.len() & !3);
        }
        let source = Source::new(isa, start, bytes).expect("complete guest source prefix");
        let block = match self.source_block(pc, source, target) {
            Ok(Some(block)) => block,
            Ok(None) => return Ok(Entry::Retry),
            Err(compile::Error::Decode(DecodeError::Invalid { pc: at, .. })) if at == pc => {
                return Ok(Entry::Event(Stop::Fault(Fault::software(
                    libc::SIGILL,
                    linux_raw_sys::general::ILL_ILLOPC as i32,
                    pc,
                ))));
            }
            Err(compile::Error::Decode(error)) => {
                return Err(io::Error::new(io::ErrorKind::Unsupported, error));
            }
            Err(compile::Error::Read(error)) => return Err(error),
        };
        let space = self.space.lock().expect("hosted address space poisoned");
        let mut code = self.code.lock().expect("hosted code poisoned");
        if code.revision() != revision {
            return Ok(Entry::Retry);
        }
        if let Some(current) = code.get(pc, isa) {
            return Ok(if unsafe { Code::runnable(&space, &current) } {
                code.admit_native(&current);
                Entry::Code(current, base, code.native_cache())
            } else {
                Entry::Changed(pc)
            });
        }
        // permit 已阻止映射编辑；编译不持 AS，Code 发布不再反取 AS。
        drop(space);
        let executable = match code.publish(block) {
            Err(error) if error.kind() == io::ErrorKind::OutOfMemory && !code.is_empty() => {
                return Ok(Entry::Full);
            }
            result => result?,
        };
        code.admit_native(&executable);
        Ok(Entry::Code(executable, base, code.native_cache()))
    }
}
