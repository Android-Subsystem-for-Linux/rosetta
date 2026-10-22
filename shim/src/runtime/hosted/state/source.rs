mod fault;

use super::*;
use crate::{
    frontend::DecodeError,
    runtime::{Executable, ExecutionThread, Fault, Stop},
};

pub(super) enum Entry {
    Code(Arc<Executable>, u64),
    Event(Stop),
}

impl State {
    pub(super) fn entry(&self, execution: &mut ExecutionThread, pc: u64) -> io::Result<Entry> {
        if !pc.is_multiple_of(4) {
            return Ok(Entry::Event(Stop::Fault(Fault::software(
                libc::SIGBUS,
                libc::BUS_ADRALN,
                pc,
            ))));
        }
        let (cached, target) = {
            let code = self.code.lock().expect("hosted code poisoned");
            (code.get(pc), code.target)
        };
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
        let page_budget = (AddressSpace::PAGE_SIZE - pc % AddressSpace::PAGE_SIZE) as usize;
        let budget = cached
            .as_ref()
            .map_or(page_budget, |code| code.artifact().source().bytes().len());
        let mut bytes = space.read_code(pc, budget);
        // 命中只读原长度；源码改变时重新确定当前块的边界，不沿用旧短块。
        if budget < page_budget
            && let Ok(observed) = &bytes
            && observed.len() >= 4
            && !cached
                .as_ref()
                .expect("short budget has a cached source")
                .artifact()
                .source()
                .matches(observed)
        {
            bytes = space.read_code(pc, page_budget);
        }
        drop(space);
        let bytes = match bytes {
            Ok(bytes) if bytes.len() >= 4 => bytes,
            Ok(_) => match self.fetch_fault(execution, pc, base)? {
                Ok(word) => word,
                Err(stop) => return Ok(Entry::Event(stop)),
            },
            Err(error) if error.raw_os_error() == Some(libc::EFAULT) => {
                match self.fetch_fault(execution, pc, base)? {
                    Ok(word) => word,
                    Err(stop) => return Ok(Entry::Event(stop)),
                }
            }
            Err(error) => return Err(error),
        };
        if let Some(cached) = cached
            && cached.artifact().source().matches(&bytes)
        {
            return Ok(Entry::Code(cached, base));
        }
        let source = match Code::source(pc, &bytes, target) {
            Ok(source) => source,
            Err(DecodeError::Invalid { .. }) => {
                return Ok(Entry::Event(Stop::Fault(Fault::software(
                    libc::SIGILL,
                    linux_raw_sys::general::ILL_ILLOPC as i32,
                    pc,
                ))));
            }
            Err(error) => return Err(io::Error::new(io::ErrorKind::Unsupported, error)),
        };
        self.code
            .lock()
            .expect("hosted code poisoned")
            .publish(source)
            .map(|code| Entry::Code(code, base))
    }
}
