//! 冷绑定期间阻止所有会读取 receiver 的 handler；附着期只改变 SIGCHLD。
use std::io;

pub(super) struct Mask {
    blocked: [bool; super::SIGNALS.len()],
    previous_managed: bool,
    restore: bool,
}

impl Mask {
    fn members(signals: impl IntoIterator<Item = i32>) -> libc::sigset_t {
        // SAFETY: `libc::sigset_t` 为纯 POD C 结构体，随后立即由 `sigemptyset` 初始化。
        let mut set = unsafe { std::mem::zeroed() };
        // SAFETY: `set` 为有效局部栈变量，信号编号均来自 `SIGNALS`。
        unsafe {
            libc::sigemptyset(&mut set);
            for signal in signals {
                libc::sigaddset(&mut set, signal);
            }
        }
        set
    }

    pub fn block() -> io::Result<Self> {
        // SAFETY: `libc::sigset_t` 为纯 POD C 结构体，由下方 `pthread_sigmask` 完整写入。
        let mut previous = unsafe { std::mem::zeroed() };
        let members = Self::members(super::SIGNALS);
        let previous_managed = super::Registration::swap_managed_execution_mask(false);
        // SAFETY: `members` 与 `previous` 均为有效的栈上 `sigset_t`。
        let error = unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &members, &mut previous) };
        if error != 0 {
            super::Registration::set_managed_execution_mask(previous_managed);
            return Err(io::Error::from_raw_os_error(error));
        }
        Ok(Self {
            blocked: super::SIGNALS.map(|signal| {
                // SAFETY: `previous` 刚由 `pthread_sigmask` 写入，信号编号来自 `SIGNALS`。
                let member = unsafe { libc::sigismember(&previous, signal) };
                member != 0
            }),
            previous_managed,
            restore: true,
        })
    }

    pub fn was_blocked(&self) -> bool {
        super::SIGNALS
            .into_iter()
            .zip(self.blocked)
            .any(|(signal, blocked)| signal == libc::SIGCHLD && blocked)
    }

    pub fn unblock(mut self) -> io::Result<()> {
        self.restore(false)?;
        self.restore = false;
        Ok(())
    }

    pub fn set(blocked: bool) -> io::Result<()> {
        let action = if blocked {
            libc::SIG_BLOCK
        } else {
            libc::SIG_UNBLOCK
        };
        Self::apply(action, &Self::members([libc::SIGCHLD]))
    }

    fn restore(&self, failed: bool) -> io::Result<()> {
        let unblock =
            super::SIGNALS
                .into_iter()
                .zip(self.blocked)
                .filter_map(|(signal, blocked)| {
                    (!blocked || (!failed && signal == libc::SIGCHLD)).then_some(signal)
                });
        Self::apply(libc::SIG_UNBLOCK, &Self::members(unblock))?;
        if self.previous_managed {
            super::Registration::set_managed_execution_mask(true);
        }
        Ok(())
    }

    fn apply(action: i32, members: &libc::sigset_t) -> io::Result<()> {
        // SAFETY: `members` 为有效只读 `sigset_t`，`action` 为合法 `SIG_BLOCK`/`SIG_UNBLOCK`。
        let error = unsafe { libc::pthread_sigmask(action, members, std::ptr::null_mut()) };
        if error != 0 {
            Err(io::Error::from_raw_os_error(error))
        } else {
            Ok(())
        }
    }
}

impl Drop for Mask {
    fn drop(&mut self) {
        if self.restore
            && let Err(error) = self.restore(true)
        {
            log::error!("failed to restore control signal mask after binding error: {error}");
        }
    }
}
