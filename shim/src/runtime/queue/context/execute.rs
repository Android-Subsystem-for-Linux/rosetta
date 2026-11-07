//! 当前 Context 的入场门；共享 Interrupt 和原 Msg 是唯一协议状态。
use super::*;
use crate::runtime::{Executable, ExecutionThread, JumpTables, RunControl};

impl Context<'_, '_> {
    /// 原生入场与冷取码失败共用顺序；内部通知不消费真实的共享中断。
    pub fn poll_interrupt(
        &mut self,
        execution: &mut ExecutionThread,
        control: &RunControl,
    ) -> io::Result<Option<Stop>> {
        execution.acknowledge_interrupt()?;
        if control.is_paused_or_stopping() {
            return Ok(Some(Stop::Interrupted));
        }
        Ok(self.take_interrupt())
    }

    /// 完成编译后、每次真实入场前调用；内部控制通知不能冒充 Linux 事件。
    ///
    /// # Safety
    /// 与 ExecutionThread::run 相同，且本 Context、线程和代码共享的映射
    /// 在整个调用期间保持稳定；需要运行中中断时，控制 pipe 已由本执行线程绑定。
    /// tables 非空时，其全部入口须属于同一 Code/Target 和地址窗口；调用方
    /// 在整个调用期间持有该 Code 的执行许可，禁止释放已撤销的产物或编辑映射。
    pub unsafe fn execute(
        &mut self,
        execution: &mut ExecutionThread,
        code: &Executable,
        window_base: u64,
        control: &RunControl,
        tables: Option<&JumpTables>,
    ) -> io::Result<Stop> {
        // 本地条件必须在最后一次 ack 后检查，后面不再清 pending。
        // 内部暂停/停止不能消费真正的 TC.Interrupt 或冒充 guest 事件。
        if let Some(stop) = self.poll_interrupt(execution, control)? {
            return Ok(stop);
        }
        if code.artifact().entry() != self.thread.frame.pc {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "compiled entry differs from current Context PC",
            ));
        }
        // SAFETY: Msg 覆盖页在 Thread 存活期间固定（Thread::new）；与 frame 是不相交的字段。
        let message = unsafe { &*self.thread.message.as_ptr().add(MSG_STATE_OFFSET).cast() };
        unsafe {
            execution.execute(
                code,
                &mut self.thread.frame,
                window_base,
                Some(message),
                tables,
            )
        }
    }
}
