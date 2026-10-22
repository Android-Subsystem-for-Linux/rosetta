//! 上游双页 syscall 服务；只读请求序号只由 Sentry 修改。
mod futex;
mod message;

use super::{RunControl, abi};
use std::{
    io,
    ptr::NonNull,
    sync::atomic::{AtomicU32, Ordering},
};

/// 借用唯一地址空间的真实共享页，不另建映射或拥有区域。
/// 请求页是 R，回复页是 RW；成员不含第二份共享 payload。
pub struct Message {
    request: NonNull<u8>,
    reply: NonNull<u8>,
    // 仅在有效回复唤醒了唯一 Sentry 后推进，用于有条件的关闭唤醒。
    delivered: AtomicU32,
}

// 创建者保证共享页直到服务和所有关闭调用结束仍映射且权限不变。
// 唯一服务线程读 payload/写 ret；关闭者只读 state 和本地 delivered。
unsafe impl Send for Message {}
unsafe impl Sync for Message {}

impl Message {
    /// 运行真实序号/futex 握手。dispatch 返回 Linux 原始返回值；Err 表示
    /// 服务不可继续，未完成的请求依赖执行器死亡确认取消，绝不伪造成功。
    ///
    /// # Safety
    /// 本 Message 生命周期只能启动一次服务，不允许顺序重启。映射与 Sentry
    /// 所有权满足 new 的全部要求；所有调用必须共享同一个 RunControl。
    /// dispatch 必须保持协议页不变，且与其他映射读者/执行线程正确同步。
    pub unsafe fn serve(
        &self,
        control: &RunControl,
        mut dispatch: impl FnMut(u64, [u64; 6]) -> io::Result<i64>,
    ) -> io::Result<()> {
        let mut expected = 1u32;
        loop {
            if control.is_stopping() {
                return Ok(());
            }
            let current = self.state().load(Ordering::Acquire);
            if current != expected {
                match futex::wait(self.state(), current) {
                    Ok(()) => {}
                    Err(error)
                        if matches!(error.raw_os_error(), Some(libc::EINTR | libc::EAGAIN)) => {}
                    Err(error) => return Err(error),
                }
                continue;
            }
            let (number, arguments) = unsafe { self.request() };
            let result = dispatch(number, arguments)?;
            self.result().store(result as u64, Ordering::Release);
            // Sentry 可能尚未进入 WAIT。state 不变，没有 reply 序号，必须
            // 与上游一样重复 wake，直到实际唤醒一名等待者。
            loop {
                if control.is_stopping() {
                    return Ok(());
                }
                if futex::wake(self.state())? == 1 {
                    self.delivered.store(expected, Ordering::Release);
                    expected = expected.wrapping_add(1);
                    break;
                }
                std::hint::spin_loop();
            }
        }
    }

    /// 请求停止并做一次有条件唤醒。控制者必须重复调用到真实线程退出，
    /// 再 join，封住 worker 检查 stop 后才进入 WAIT 的窗口。
    ///
    /// 只在 state 仍等于已交付序号时唤醒；新请求已发布则 EAGAIN，不会把
    /// Sentry 的 reply WAIT 当作 worker WAIT 唤醒。没有正常路径周期超时、
    /// 共享字段写入或目标 TID 复用风险。此方法不宣告 Sentry 已确认死亡。
    /// 非 EAGAIN 错误保留真实 errno；不能据此释放映射，调用方仍须等待线程
    /// 退出，或走执行器终止/死亡确认。所有调用使用 serve 的同一个 RunControl。
    pub fn wake_for_shutdown(&self, control: &RunControl) -> io::Result<usize> {
        control.request_stop()?;
        match futex::wake_if(
            self.state(),
            control,
            self.delivered.load(Ordering::Acquire),
        ) {
            Err(error) if error.raw_os_error() == Some(libc::EAGAIN) => Ok(0),
            result => result,
        }
    }
}
