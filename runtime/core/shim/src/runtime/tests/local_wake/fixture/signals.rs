use super::*;
use std::sync::atomic::AtomicUsize;

static HOST_CHLD: AtomicUsize = AtomicUsize::new(0);
static HOST_PIPE: AtomicUsize = AtomicUsize::new(0);

impl Fixture {
    pub fn new() -> Self {
        let mut fixture: Self = unsafe { std::mem::zeroed() };
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_flags = libc::SA_SIGINFO;
        action.sa_sigaction = Self::record as *const () as usize;
        unsafe {
            assert_eq!(libc::sigemptyset(&mut action.sa_mask), 0);
            assert_eq!(
                libc::pthread_sigmask(
                    libc::SIG_BLOCK,
                    std::ptr::null(),
                    &mut fixture.previous_mask
                ),
                0
            );
            assert_eq!(
                libc::sigaction(libc::SIGCHLD, &action, &mut fixture.previous_chld),
                0
            );
            assert_eq!(
                libc::sigaction(libc::SIGPIPE, &action, &mut fixture.previous_pipe),
                0
            );
        }
        Self::set_blocked(libc::SIGPIPE, false);
        Self::assert_callbacks(0, 0);
        fixture
    }

    pub fn blocked(signal: i32) -> bool {
        let mut mask = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, std::ptr::null(), &mut mask) },
            0
        );
        unsafe { libc::sigismember(&mask, signal) == 1 }
    }

    pub fn pending() -> bool {
        let mut mask = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::sigpending(&mut mask) }, 0);
        unsafe { libc::sigismember(&mask, libc::SIGCHLD) == 1 }
    }

    pub fn set_blocked(signal: i32, blocked: bool) {
        let mut mask = unsafe { std::mem::zeroed() };
        unsafe {
            assert_eq!(libc::sigemptyset(&mut mask), 0);
            assert_eq!(libc::sigaddset(&mut mask, signal), 0);
            let operation = if blocked {
                libc::SIG_BLOCK
            } else {
                libc::SIG_UNBLOCK
            };
            assert_eq!(
                libc::pthread_sigmask(operation, &mask, std::ptr::null_mut()),
                0
            );
        }
        assert_eq!(Self::blocked(signal), blocked);
    }

    pub fn assert_callbacks(chld: usize, pipe: usize) {
        assert_eq!(
            HOST_CHLD.load(Ordering::Acquire),
            chld,
            "old SIGCHLD callback"
        );
        assert_eq!(
            HOST_PIPE.load(Ordering::Acquire),
            pipe,
            "unexpected SIGPIPE"
        );
    }

    pub fn check_host_callbacks() {
        // 真正经过已安装的 dispatcher/旧链与原生 SIGPIPE，排除计数器
        // 永远不被调用也能“证明零误投”的空阳性；随后才开始目标操作。
        let blocked = Self::blocked(libc::SIGCHLD);
        Self::set_blocked(libc::SIGCHLD, false);
        assert_eq!(unsafe { libc::raise(libc::SIGCHLD) }, 0);
        assert_eq!(unsafe { libc::raise(libc::SIGPIPE) }, 0);
        Self::assert_callbacks(1, 1);
        HOST_CHLD.store(0, Ordering::Release);
        HOST_PIPE.store(0, Ordering::Release);
        Self::set_blocked(libc::SIGCHLD, blocked);
    }

    unsafe extern "C" fn record(signal: i32, _info: *mut libc::siginfo_t, _raw: *mut libc::c_void) {
        match signal {
            libc::SIGCHLD => {
                HOST_CHLD.fetch_add(1, Ordering::Release);
            }
            libc::SIGPIPE => {
                HOST_PIPE.fetch_add(1, Ordering::Release);
            }
            _ => {}
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        unsafe {
            assert_eq!(
                libc::sigaction(libc::SIGCHLD, &self.previous_chld, std::ptr::null_mut()),
                0
            );
            assert_eq!(
                libc::sigaction(libc::SIGPIPE, &self.previous_pipe, std::ptr::null_mut()),
                0
            );
            assert_eq!(
                libc::pthread_sigmask(libc::SIG_SETMASK, &self.previous_mask, std::ptr::null_mut()),
                0
            );
        }
    }
}
