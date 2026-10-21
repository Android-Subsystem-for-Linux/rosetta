use super::*;

pub(super) struct Snapshot(libc::sigset_t);

impl Snapshot {
    pub fn query() -> Self {
        let mut mask = unsafe { std::mem::zeroed() };
        let error =
            unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut mask) };
        assert_eq!(error, 0);
        Self(mask)
    }

    pub fn with(&self, signal: i32, blocked: bool) -> Self {
        let mut mask = self.0;
        let result = if blocked {
            unsafe { libc::sigaddset(&mut mask, signal) }
        } else {
            unsafe { libc::sigdelset(&mut mask, signal) }
        };
        assert_eq!(result, 0);
        Self(mask)
    }

    pub fn configured(&self, combination: u32, control: bool) -> Self {
        let mut configured = self
            .with(CONTROL, control)
            .with(libc::SIGUSR1, true)
            .with(libc::SIGUSR2, false);
        for (index, signal) in FIVE.into_iter().enumerate() {
            configured = configured.with(signal, combination & (1 << index) != 0);
        }
        configured
    }

    pub fn bits(&self) -> u64 {
        (1..=linux_raw_sys::general::_NSIG as i32).fold(0, |value, signal| {
            let member = unsafe { libc::sigismember(&self.0, signal) };
            assert!(member >= 0);
            value | ((member as u64) << (signal - 1))
        })
    }

    pub fn apply(&self) {
        let error =
            unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &self.0, std::ptr::null_mut()) };
        assert_eq!(error, 0);
        assert_eq!(Self::query().bits(), self.bits());
    }
}
