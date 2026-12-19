//! 冷绑定期间阻止所有会读取 receiver 的 handler；附着期只改变 SIGCHLD。
use std::io;

pub(in crate::runtime) fn sigset_with(signals: impl IntoIterator<Item = i32>) -> libc::sigset_t {
    // SAFETY: `libc::sigset_t` 为纯 POD C 结构体，随后立即由 `sigemptyset` 初始化。
    let mut set = unsafe { std::mem::zeroed() };
    // SAFETY: `set` 为有效局部栈变量，逐个加入调用方指定的信号编号。
    unsafe {
        libc::sigemptyset(&mut set);
        for signal in signals {
            libc::sigaddset(&mut set, signal);
        }
    }
    set
}

pub(in crate::runtime) fn sigset_all_except(
    excluded: impl IntoIterator<Item = i32>,
) -> libc::sigset_t {
    // SAFETY: `libc::sigset_t` 为纯 POD C 结构体，随后立即由 `sigfillset` 初始化。
    let mut set = unsafe { std::mem::zeroed() };
    // SAFETY: `set` 为有效局部栈变量，先填满再移除不屏蔽的同步故障信号。
    unsafe {
        libc::sigfillset(&mut set);
        for signal in excluded {
            libc::sigdelset(&mut set, signal);
        }
    }
    set
}

pub(in crate::runtime) fn pthread_sigmask(
    action: i32,
    set: &libc::sigset_t,
    previous: Option<&mut libc::sigset_t>,
) -> io::Result<()> {
    let old = previous.map_or(std::ptr::null_mut(), std::ptr::from_mut);
    // SAFETY: `set` 为有效只读 `sigset_t`，`old` 为空指针或有效可写局部 `sigset_t`。
    let error = unsafe { libc::pthread_sigmask(action, set, old) };
    if error != 0 {
        Err(io::Error::from_raw_os_error(error))
    } else {
        Ok(())
    }
}

pub(super) struct Mask {
    blocked: [bool; super::SIGNALS.len()],
    previous_managed: bool,
    restore: bool,
}

impl Mask {
    pub fn block() -> io::Result<Self> {
        let mut previous = sigset_with([]);
        let members = sigset_with(super::SIGNALS);
        let previous_managed = super::Registration::swap_managed_execution_mask(false);
        if let Err(error) = pthread_sigmask(libc::SIG_BLOCK, &members, Some(&mut previous)) {
            super::Registration::set_managed_execution_mask(previous_managed);
            return Err(error);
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
        pthread_sigmask(action, &sigset_with([libc::SIGCHLD]), None)
    }

    fn restore(&self, failed: bool) -> io::Result<()> {
        let unblock =
            super::SIGNALS
                .into_iter()
                .zip(self.blocked)
                .filter_map(|(signal, blocked)| {
                    (!blocked || (!failed && signal == libc::SIGCHLD)).then_some(signal)
                });
        pthread_sigmask(libc::SIG_UNBLOCK, &sigset_with(unblock), None)?;
        if self.previous_managed {
            super::Registration::set_managed_execution_mask(true);
        }
        Ok(())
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
