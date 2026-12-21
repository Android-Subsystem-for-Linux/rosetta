use super::*;

pub(super) struct Fixture;

impl Fixture {
    pub fn child(name: &str) -> bool {
        crate::runtime::tests::isolated(&format!("runtime::tests::control_drain::{name}"))
    }

    pub fn complete() -> ! {
        crate::runtime::tests::isolated_complete()
    }

    pub fn pipe(packet: bool) -> (OwnedFd, OwnedFd, usize) {
        crate::runtime::tests::support::packet_pipe(packet)
    }

    pub fn write(writer: &OwnedFd, bytes: &[u8]) {
        assert_eq!(rustix::io::write(writer, bytes).unwrap(), bytes.len());
    }

    /// 只查询真实内核可读字节，不消费通知，不模拟 Slot 内部状态。
    pub fn unread(reader: i32) -> usize {
        crate::runtime::tests::support::pipe_unread(reader)
    }
}

/// 只在不执行guest的制备窗口屏蔽CHLD，强制真实标准信号合并；随后恢复。
pub(super) struct Blocked {
    _guard: crate::runtime::tests::SigMaskGuard,
}

impl Blocked {
    pub fn new() -> Self {
        let guard = crate::runtime::tests::SigMaskGuard::apply(libc::SIG_BLOCK, [libc::SIGCHLD]);
        // SAFETY: `guard.previous()` 为已初始化的 `sigset_t`。
        assert_eq!(
            unsafe { libc::sigismember(guard.previous(), libc::SIGCHLD) },
            0
        );
        Self { _guard: guard }
    }

    pub fn pending() -> bool {
        let mut pending = crate::runtime::signal::mask::sigset_with([]);
        // SAFETY: `pending` 为有效的可写局部 `sigset_t`。
        assert_eq!(unsafe { libc::sigpending(&mut pending) }, 0);
        // SAFETY: `pending` 刚由 `sigpending` 写入。
        unsafe { libc::sigismember(&pending, libc::SIGCHLD) != 0 }
    }
}
