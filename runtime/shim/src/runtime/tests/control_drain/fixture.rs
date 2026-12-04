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
        let mut descriptors = [-1; 2];
        let flags = libc::O_CLOEXEC | libc::O_NONBLOCK | if packet { libc::O_DIRECT } else { 0 };
        assert_eq!(unsafe { libc::pipe2(descriptors.as_mut_ptr(), flags) }, 0);
        let reader = unsafe { OwnedFd::from_raw_fd(descriptors[0]) };
        let writer = unsafe { OwnedFd::from_raw_fd(descriptors[1]) };
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        assert!(page > 0);
        // 四个短packet各占一个page；16K页设备也必须容纳四个packet。
        let requested = (page as i32 * 4).max(16384);
        let capacity = unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_SETPIPE_SZ, requested) };
        assert!(capacity >= requested, "{:?}", io::Error::last_os_error());
        assert_eq!(
            unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_GETPIPE_SZ) },
            capacity
        );
        (reader, writer, capacity as usize)
    }

    pub fn write(writer: &OwnedFd, bytes: &[u8]) {
        assert_eq!(rustix::io::write(writer, bytes).unwrap(), bytes.len());
    }

    /// 只查询真实内核可读字节，不消费通知，不模拟 Slot 内部状态。
    pub fn unread(reader: i32) -> usize {
        let mut bytes = -1i32;
        assert_eq!(
            unsafe { libc::ioctl(reader, libc::FIONREAD, &mut bytes) },
            0
        );
        assert!(bytes >= 0);
        bytes as usize
    }
}

/// 只在不执行guest的制备窗口屏蔽CHLD，强制真实标准信号合并；随后恢复。
pub(super) struct Blocked(libc::sigset_t);

impl Blocked {
    pub fn new() -> Self {
        let mut control: libc::sigset_t = unsafe { std::mem::zeroed() };
        let mut previous: libc::sigset_t = unsafe { std::mem::zeroed() };
        unsafe {
            assert_eq!(libc::sigemptyset(&mut control), 0);
            assert_eq!(libc::sigaddset(&mut control, libc::SIGCHLD), 0);
            assert_eq!(
                libc::pthread_sigmask(libc::SIG_BLOCK, &control, &mut previous),
                0
            );
            assert_eq!(libc::sigismember(&previous, libc::SIGCHLD), 0);
        }
        Self(previous)
    }

    pub fn pending() -> bool {
        let mut pending: libc::sigset_t = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::sigpending(&mut pending) }, 0);
        unsafe { libc::sigismember(&pending, libc::SIGCHLD) != 0 }
    }
}

impl Drop for Blocked {
    fn drop(&mut self) {
        assert_eq!(
            unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &self.0, std::ptr::null_mut()) },
            0
        );
    }
}
