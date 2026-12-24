use super::*;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

static CALLS: AtomicUsize = AtomicUsize::new(0);
static LAST_SIGNAL: AtomicI32 = AtomicI32::new(0);

#[derive(Clone, Copy, Debug)]
pub(super) struct Action {
    pub handler: usize,
    pub flags: i32,
}

impl Action {
    pub fn query() -> Self {
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::sigaction(libc::SIGCHLD, std::ptr::null(), &mut action) },
            0
        );
        Self {
            handler: action.sa_sigaction,
            flags: action.sa_flags,
        }
    }

    pub fn assert_dispatcher(&self, expected: Self) {
        assert_ne!(self.handler, libc::SIG_DFL);
        assert_ne!(self.handler, libc::SIG_IGN);
        assert_eq!(self.handler, expected.handler);
        assert_eq!(self.flags & libc::SA_RESETHAND, 0);
    }
}

pub(super) struct Fixture {
    previous: libc::sigaction,
    blocked: bool,
}

impl Fixture {
    pub fn child(name: &str) -> bool {
        crate::runtime::tests::isolated(&format!("runtime::tests::control_signals::{name}"))
    }

    pub fn complete() -> ! {
        crate::runtime::tests::isolated_complete()
    }

    pub fn new(handler: usize, flags: i32) -> Self {
        let mut previous: libc::sigaction = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::sigaction(libc::SIGCHLD, std::ptr::null(), &mut previous) },
            0
        );
        let mut set: libc::sigset_t = unsafe { std::mem::zeroed() };
        let mut old_mask: libc::sigset_t = unsafe { std::mem::zeroed() };
        unsafe {
            libc::sigemptyset(&mut set);
            libc::sigaddset(&mut set, libc::SIGCHLD);
            assert_eq!(
                libc::pthread_sigmask(libc::SIG_UNBLOCK, &set, &mut old_mask),
                0
            );
        }
        let fixture = Self {
            previous,
            blocked: unsafe { libc::sigismember(&old_mask, libc::SIGCHLD) } != 0,
        };
        Self::set(handler, flags);
        fixture
    }

    pub fn set(handler: usize, flags: i32) {
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = handler;
        action.sa_flags = flags;
        unsafe {
            libc::sigemptyset(&mut action.sa_mask);
            assert_eq!(
                libc::sigaction(libc::SIGCHLD, &action, std::ptr::null_mut()),
                0
            );
        }
    }

    pub fn custom() -> usize {
        Self::record as *const () as usize
    }

    pub fn reset_calls() {
        LAST_SIGNAL.store(0, Ordering::Relaxed);
        CALLS.store(0, Ordering::Release);
    }

    pub fn assert_calls(expected: usize) {
        assert_eq!(CALLS.load(Ordering::Acquire), expected);
        if expected > 0 {
            assert_eq!(LAST_SIGNAL.load(Ordering::Relaxed), libc::SIGCHLD);
        }
    }

    pub fn raise_host() {
        // 这个普通原生线程从未创建 ExecutionThread，更未绑定控制 pipe。
        thread::spawn(|| assert_eq!(unsafe { libc::raise(libc::SIGCHLD) }, 0))
            .join()
            .unwrap();
    }

    unsafe extern "C" fn record(signal: i32, _info: *mut libc::siginfo_t, _raw: *mut libc::c_void) {
        LAST_SIGNAL.store(signal, Ordering::Relaxed);
        CALLS.fetch_add(1, Ordering::Release);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        assert_eq!(
            unsafe { libc::sigaction(libc::SIGCHLD, &self.previous, std::ptr::null_mut()) },
            0
        );
        let mut set: libc::sigset_t = unsafe { std::mem::zeroed() };
        unsafe {
            libc::sigemptyset(&mut set);
            libc::sigaddset(&mut set, libc::SIGCHLD);
            let operation = if self.blocked {
                libc::SIG_BLOCK
            } else {
                libc::SIG_UNBLOCK
            };
            assert_eq!(
                libc::pthread_sigmask(operation, &set, std::ptr::null_mut()),
                0
            );
        }
    }
}
