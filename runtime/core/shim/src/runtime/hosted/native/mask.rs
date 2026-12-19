use crate::runtime::signal::mask::{pthread_sigmask, sigset_all_except, sigset_with};
use std::io;

/// 让新 pthread 从出生起就屏蔽 CHLD；只暂时改变创建者的 mask。
pub(super) struct BirthMask(libc::sigset_t);

impl BirthMask {
    pub(super) fn block() -> io::Result<Self> {
        let signal = sigset_with([libc::SIGCHLD]);
        let mut previous = sigset_with([]);
        pthread_sigmask(libc::SIG_BLOCK, &signal, Some(&mut previous))?;
        Ok(Self(previous))
    }

    pub(super) fn execution() -> io::Result<()> {
        let signals = sigset_all_except([
            libc::SIGSEGV,
            libc::SIGBUS,
            libc::SIGILL,
            libc::SIGFPE,
            libc::SIGTRAP,
        ]);
        pthread_sigmask(libc::SIG_SETMASK, &signals, None)?;
        crate::runtime::signal::Registration::set_managed_execution_mask(true);
        Ok(())
    }
}

impl Drop for BirthMask {
    fn drop(&mut self) {
        if let Err(error) = pthread_sigmask(libc::SIG_SETMASK, &self.0, None) {
            log::error!("cannot restore creator signal mask: {error}");
            std::process::abort();
        }
    }
}
