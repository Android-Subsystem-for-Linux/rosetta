mod descriptors;
mod signals;

use super::*;

pub(super) struct Fixture {
    previous_chld: libc::sigaction,
    previous_pipe: libc::sigaction,
    previous_mask: libc::sigset_t,
}

impl Fixture {
    pub fn child(name: &str) -> bool {
        crate::runtime::tests::isolated(&format!("runtime::tests::local_wake::{name}"))
    }

    pub fn complete() -> ! {
        crate::runtime::tests::isolated_complete()
    }

    pub fn pipe() -> (OwnedFd, OwnedFd) {
        let (reader, writer, _) = crate::runtime::tests::support::packet_pipe(true);
        (reader, writer)
    }

    pub fn unread(fd: i32) -> usize {
        crate::runtime::tests::support::pipe_unread(fd)
    }

    pub fn warm() {
        // 日志/TLS 等进程级初始化不与每个 pair 的 FD 回收相混淆。
        thread::spawn(|| {
            Self::set_blocked(libc::SIGCHLD, true);
            let (execution, wake) = ExecutionThread::new_with_wake().unwrap();
            drop(wake);
            drop(execution);
            assert!(Self::blocked(libc::SIGCHLD));
        })
        .join()
        .unwrap();
        Self::assert_callbacks(0, 0);
        Self::check_host_callbacks();
    }

    pub fn notify_until_finished<T>(wake: &Wake, worker: &thread::JoinHandle<T>) -> usize {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut sent = 0;
        while !worker.is_finished() {
            match wake.notify() {
                Ok(()) => sent += 1,
                Err(error) => assert!(
                    matches!(
                        error.raw_os_error(),
                        Some(libc::EAGAIN | libc::EINTR | libc::EPIPE)
                    ),
                    "unexpected internal notification error: {error}"
                ),
            }
            assert!(Instant::now() < deadline, "native thread did not retire");
            thread::sleep(Duration::from_millis(1));
        }
        sent
    }
}
