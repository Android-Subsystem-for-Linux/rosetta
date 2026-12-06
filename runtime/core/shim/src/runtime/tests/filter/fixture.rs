use super::*;
use std::{
    io::Read,
    net::Shutdown,
    os::{fd::AsRawFd, unix::net::UnixStream},
};

/// 未过滤父进程创建的存活单线程对端；关闭控制端后必须真正 waitpid 回收。
pub(super) struct Fixture {
    pub process: u64,
    control: UnixStream,
}

impl Fixture {
    pub fn child(name: &str) -> bool {
        crate::runtime::tests::isolated(&format!("runtime::tests::filter::{name}"))
    }

    /// 只能在全部线程 join、跨 PID 对端 waitpid 回收之后调用。
    pub fn complete() -> ! {
        crate::runtime::tests::isolated_complete()
    }

    pub fn new() -> Self {
        let (control, peer) = UnixStream::pair().unwrap();
        let parent_pid = unsafe { libc::getpid() };
        let parent_fd = control.as_raw_fd();
        let peer_fd = peer.as_raw_fd();
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "{:?}", io::Error::last_os_error());
        if pid == 0 {
            // fork后的Rust多线程进程里不访问分配器/锁/析构，只做native调用。
            unsafe {
                libc::close(parent_fd);
                if libc::syscall(
                    libc::SYS_prctl,
                    libc::PR_SET_PDEATHSIG as libc::c_ulong,
                    libc::SIGKILL as libc::c_ulong,
                    0 as libc::c_ulong,
                    0 as libc::c_ulong,
                    0 as libc::c_ulong,
                ) != 0
                    || libc::syscall(libc::SYS_getppid) != libc::c_long::from(parent_pid)
                {
                    libc::_exit(90);
                }
                let ready = 1u8;
                if libc::write(peer_fd, (&ready as *const u8).cast(), 1) != 1 {
                    libc::_exit(91);
                }
                let mut byte = 0u8;
                loop {
                    let result = libc::read(peer_fd, (&mut byte as *mut u8).cast(), 1);
                    if result == 0 {
                        libc::_exit(0);
                    }
                    if result < 0 {
                        #[cfg(target_os = "android")]
                        let errno = *libc::__errno();
                        #[cfg(target_os = "linux")]
                        let errno = *libc::__errno_location();
                        if errno != libc::EINTR {
                            libc::_exit(92);
                        }
                    }
                }
            }
        }
        drop(peer);
        let mut fixture = Self {
            process: pid as u64,
            control,
        };
        fixture
            .control
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut ready = [0u8];
        fixture.control.read_exact(&mut ready).unwrap();
        assert_eq!(ready, [1]);
        // 对端已设置父死亡信号并握手，在整个测试期间保持真实存活。
        Call::signal_zero(fixture.process, fixture.process).success(0);
        fixture
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.control.shutdown(Shutdown::Both);
        let mut status = 0;
        loop {
            let waited = unsafe { libc::waitpid(self.process as i32, &mut status, 0) };
            if waited == self.process as i32 {
                break;
            }
            assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EINTR));
        }
        if !thread::panicking() {
            assert!(libc::WIFEXITED(status));
            assert_eq!(libc::WEXITSTATUS(status), 0);
        }
    }
}
