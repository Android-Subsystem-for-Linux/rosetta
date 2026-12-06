//! 进程内的执行许可与映射暂停；不复制或修改共享 systrap 协议状态。
mod suspension;

use std::{
    io,
    sync::{
        Mutex, RwLock, RwLockReadGuard,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
};

pub use suspension::Suspension;

const STOP: u32 = 1;
const PAUSE: u32 = 2;

#[derive(Default)]
pub struct RunControl {
    command: AtomicU32,
    /// 代码区回收后递增，通知执行线程各自回收其 mimalloc 线程堆与冷恢复缓存。
    collect_epoch: AtomicU64,
    execution: RwLock<()>,
    edit: Mutex<()>,
}

/// 执行线程持有期间，映射编辑者不能取得唯一写许可。
pub struct ExecutionPermit<'a> {
    _guard: RwLockReadGuard<'a, ()>,
}

impl RunControl {
    pub fn is_stopping(&self) -> bool {
        self.command.load(Ordering::Acquire) & STOP != 0
    }

    pub fn is_paused_or_stopping(&self) -> bool {
        self.command.load(Ordering::Acquire) != 0
    }

    pub(in crate::runtime) fn request_collect(&self) {
        self.collect_epoch.fetch_add(1, Ordering::Release);
    }

    pub(in crate::runtime) fn take_collect(&self, seen: &mut u64) -> bool {
        let current = self.collect_epoch.load(Ordering::Acquire);
        if current != *seen {
            *seen = current;
            true
        } else {
            false
        }
    }

    /// STOP 永不复位；同时唤醒暂停等待者，不能依赖下一次恢复。
    /// 运行中线程及共享协议等待点的通知由持有者负责，本对象不保存唤醒端。
    pub fn request_stop(&self) -> io::Result<()> {
        self.command.fetch_or(STOP, Ordering::Release);
        self.wake()
    }

    /// 暂停结束后取得读许可，停止返回 None；许可覆盖实际取码与执行活期。
    /// Context 入场仍须在确认原生通知后重验本地命令，不能只依赖此处检查。
    pub fn enter(&self) -> io::Result<Option<ExecutionPermit<'_>>> {
        loop {
            let command = self.command.load(Ordering::Acquire);
            if command & STOP != 0 {
                return Ok(None);
            }
            if command & PAUSE != 0 {
                self.wait(command)?;
                continue;
            }
            let guard = self
                .execution
                .read()
                .map_err(|_| io::Error::other("execution permit lock is poisoned"))?;
            // 关闭“检查 command 后、取得读锁前”的暂停/停止窗口。
            if self.command.load(Ordering::Acquire) == 0 {
                return Ok(Some(ExecutionPermit { _guard: guard }));
            }
            drop(guard);
        }
    }

    pub(in crate::runtime) fn word(&self) -> &AtomicU32 {
        &self.command
    }

    fn wait(&self, expected: u32) -> io::Result<()> {
        let result = unsafe {
            libc::syscall(
                libc::SYS_futex,
                self.command.as_ptr(),
                libc::FUTEX_WAIT | libc::FUTEX_PRIVATE_FLAG,
                expected,
                std::ptr::null::<libc::timespec>(),
            )
        };
        if result < 0 {
            let error = io::Error::last_os_error();
            if !matches!(error.raw_os_error(), Some(libc::EINTR | libc::EAGAIN)) {
                return Err(error);
            }
        }
        Ok(())
    }

    fn wake(&self) -> io::Result<()> {
        let result = unsafe {
            libc::syscall(
                libc::SYS_futex,
                self.command.as_ptr(),
                libc::FUTEX_WAKE | libc::FUTEX_PRIVATE_FLAG,
                i32::MAX as u32,
            )
        };
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn clear_pause(&self) -> io::Result<()> {
        self.command.fetch_and(!PAUSE, Ordering::Release);
        self.wake()
    }
}

#[cfg(test)]
mod tests;
