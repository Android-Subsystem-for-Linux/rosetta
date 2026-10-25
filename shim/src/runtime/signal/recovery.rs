//! 同步故障与控制中断共用唯一的 Artifact 恢复路径。
use super::*;
use crate::runtime::context::SignalContext;

pub(super) struct Recovered {
    pub native_pc: u64,
    pub syndrome: Option<u64>,
    pub memory: bool,
}

impl Active {
    pub(super) unsafe fn recover(
        &self,
        context: &mut SignalContext<'_>,
        offset: u32,
        memory_fault: bool,
    ) -> Result<Recovered, SignalFailure> {
        let native = context.capture()?;
        let executable = unsafe { &*self.executable.load(Ordering::Acquire) };
        let saved = unsafe { &mut *self.frame };
        let recovered = executable
            .artifact
            .recover(offset, &native, saved, memory_fault)?;
        let points = executable.artifact.state_points();
        let point = points
            .partition_point(|point| point.start <= offset)
            .checked_sub(1)
            .and_then(|index| points.get(index))
            .filter(|point| offset < point.end);
        *saved = recovered;
        Ok(Recovered {
            native_pc: native.pc,
            syndrome: native.syndrome,
            memory: point.is_some_and(|point| point.memory),
        })
    }

    pub(super) unsafe fn redirect(&self, context: &mut SignalContext<'_>, interrupted: bool) {
        let executable = unsafe { &*self.executable.load(Ordering::Acquire) };
        let saved = unsafe { &*self.frame };
        let dit = saved.isa() == crate::source::Isa::A64
            && executable.artifact.target().guest_a64().dit();
        context.redirect(asm::fault_return_address(dit), self.frame as u64);
        if interrupted {
            context.set_return(asm::INTERRUPTED);
        }
    }

    pub(super) unsafe fn offset(&self, pc: u64) -> Option<u32> {
        let executable = unsafe { &*self.executable.load(Ordering::Acquire) };
        let base = executable.mapping.execute.as_ptr() as u64 + executable.offset as u64;
        pc.checked_sub(base)
            .filter(|offset| *offset < executable.artifact.code().len() as u64)
            .and_then(|offset| offset.try_into().ok())
    }
}
