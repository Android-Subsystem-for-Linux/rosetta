//! 当前 Context 的入场门；共享 Interrupt 和原 Msg 是唯一协议状态。
use super::*;
use crate::runtime::{Executable, ExecutionThread};

impl Context<'_, '_> {
    /// 完成编译后、每次真实入场前调用；内部控制通知不能冒充 Linux 事件。
    ///
    /// # Safety
    /// 与 ExecutionThread::run 相同，且本 Context、线程和代码共享的映射
    /// 在整个调用期间保持稳定；需要运行中中断时，控制 pipe 已由本执行线程绑定。
    pub unsafe fn execute(
        &mut self,
        execution: &mut ExecutionThread,
        code: &Executable,
        window_base: u64,
    ) -> io::Result<Stop> {
        execution.acknowledge_interrupt()?;
        if let Some(stop) = self.take_interrupt() {
            return Ok(stop);
        }
        if code.artifact().source().start() != self.frame.pc {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "compiled entry differs from current Context PC",
            ));
        }
        let message = self.thread.msg_word(MSG_STATE_OFFSET);
        unsafe { execution.execute(code, &mut self.frame, window_base, Some(message)) }
    }
}
