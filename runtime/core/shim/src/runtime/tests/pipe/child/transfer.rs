use super::*;
use std::{os::fd::BorrowedFd, os::unix::process::CommandExt};

impl Fixture {
    pub(super) fn inherit(command: &mut Command, input: i32, control: i32) {
        unsafe {
            command.pre_exec(move || {
                // 仅 async-signal-safe FD 操作；先独立复制，避免来源恰为
                // 目标 3/4 时一次 dup2 覆盖另一来源。
                let input_copy = libc::fcntl(input, libc::F_DUPFD_CLOEXEC, 10);
                if input_copy < 0 {
                    return Err(io::Error::last_os_error());
                }
                let control_copy = libc::fcntl(control, libc::F_DUPFD_CLOEXEC, 10);
                if control_copy < 0 {
                    let error = io::Error::last_os_error();
                    libc::close(input_copy);
                    return Err(error);
                }
                let result = if libc::dup2(input_copy, 3) < 0
                    || libc::dup2(control_copy, 4) < 0
                    || libc::fcntl(3, libc::F_SETFD, 0) < 0
                    || libc::fcntl(4, libc::F_SETFD, 0) < 0
                {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                };
                libc::close(input_copy);
                libc::close(control_copy);
                result
            });
        }
    }

    pub fn input() -> OwnedFd {
        // FD3 仅为 exec 跨越而暂清 CLOEXEC；交给生产 API 前恢复契约。
        let fd = unsafe { OwnedFd::from_raw_fd(3) };
        rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC).unwrap();
        fd
    }

    pub fn ready() {
        assert_eq!(
            rustix::net::send(
                unsafe { BorrowedFd::borrow_raw(4) },
                &[1],
                rustix::net::SendFlags::NOSIGNAL,
            )
            .unwrap(),
            1
        );
        let mut ack = [0u8];
        assert_eq!(
            rustix::io::read(unsafe { BorrowedFd::borrow_raw(4) }, &mut ack).unwrap(),
            1
        );
        assert_eq!(ack, [2]);
    }

    pub fn await_kill() -> ! {
        loop {
            unsafe { libc::pause() };
        }
    }
}
