use super::*;

pub(super) struct Child {
    pid: libc::pid_t,
    finished: bool,
}

#[derive(Debug)]
pub(super) struct Wait {
    pub pid: libc::pid_t,
    pub result: libc::pid_t,
    pub errno: i32,
    pub status: i32,
}

impl Child {
    pub fn spawn(exit: i32) -> Self {
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "{:?}", io::Error::last_os_error());
        if pid == 0 {
            // 不访问fork后继承的Rust锁/分配器，也不运行任何析构。
            unsafe { libc::_exit(exit) }
        }
        Self {
            pid,
            finished: false,
        }
    }

    pub fn wait(mut self) -> Wait {
        let result = self.wait_inner();
        self.finished = result.result == self.pid || result.errno == libc::ECHILD;
        result
    }

    fn wait_inner(&self) -> Wait {
        let mut status = 0;
        loop {
            let result = unsafe { libc::waitpid(self.pid, &mut status, 0) };
            let errno = if result == -1 {
                io::Error::last_os_error().raw_os_error().unwrap()
            } else {
                0
            };
            if errno != libc::EINTR {
                return Wait {
                    pid: self.pid,
                    result,
                    errno,
                    status,
                };
            }
        }
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        if !self.finished {
            let result = self.wait_inner();
            if !thread::panicking() {
                assert!(
                    result.result == self.pid || result.errno == libc::ECHILD,
                    "{result:?}"
                );
            }
        }
    }
}

impl Wait {
    pub fn assert_reaped(&self, expected: i32) {
        assert_eq!((self.result, self.errno), (self.pid, 0));
        assert!(libc::WIFEXITED(self.status));
        assert_eq!(libc::WEXITSTATUS(self.status), expected);
    }

    pub fn assert_auto_reaped(&self) {
        assert_eq!((self.result, self.errno), (-1, libc::ECHILD));
    }
}
