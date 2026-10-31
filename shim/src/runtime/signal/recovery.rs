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
        executable: &Executable,
        offset: u32,
        memory_fault: bool,
    ) -> Result<Recovered, SignalFailure> {
        let native = context.capture()?;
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
        context.redirect(asm::fault_return_address(self.dit), self.frame as u64);
        if interrupted {
            context.set_return(asm::INTERRUPTED);
        }
    }

    /// PC 所在的产物与偏移；不在本次代码区的已发布产物内时为 None。
    ///
    /// # Safety
    /// 当前线程正处于本次原生调用中，代码区内正在执行的产物仍被持有。
    pub(super) unsafe fn owner(&self, pc: u64) -> Option<(&Executable, u32)> {
        unsafe { (*self.mapping).owner(pc) }
    }
}
