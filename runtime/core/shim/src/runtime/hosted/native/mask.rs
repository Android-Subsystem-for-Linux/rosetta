use std::io;

/// 让新 pthread 从出生起就屏蔽 CHLD；只暂时改变创建者的 mask。
pub(super) struct BirthMask(libc::sigset_t);

impl BirthMask {
    pub(super) fn block() -> io::Result<Self> {
        let mut signal = unsafe { std::mem::zeroed() };
        let mut previous = unsafe { std::mem::zeroed() };
        unsafe {
            libc::sigemptyset(&mut signal);
            libc::sigaddset(&mut signal, libc::SIGCHLD);
        }
        Self::result(unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &signal, &mut previous) })?;
        Ok(Self(previous))
    }

    pub(super) fn execution() -> io::Result<()> {
        let mut signals = unsafe { std::mem::zeroed() };
        unsafe {
            libc::sigfillset(&mut signals);
            for signal in [
                libc::SIGSEGV,
                libc::SIGBUS,
                libc::SIGILL,
                libc::SIGFPE,
                libc::SIGTRAP,
            ] {
                libc::sigdelset(&mut signals, signal);
            }
        }
        Self::result(unsafe {
            libc::pthread_sigmask(libc::SIG_SETMASK, &signals, std::ptr::null_mut())
        })?;
        crate::runtime::signal::Registration::set_managed_execution_mask(true);
        Ok(())
    }

    fn result(error: i32) -> io::Result<()> {
        if error == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(error))
        }
    }
}

impl Drop for BirthMask {
    fn drop(&mut self) {
        if let Err(error) = Self::result(unsafe {
            libc::pthread_sigmask(libc::SIG_SETMASK, &self.0, std::ptr::null_mut())
        }) {
            log::error!("cannot restore creator signal mask: {error}");
            std::process::abort();
        }
    }
}
