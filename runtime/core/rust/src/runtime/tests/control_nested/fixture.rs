mod mask;

use super::*;
use linux_raw_sys::general::kernel_sigset_t as KernelMask;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

#[cfg(target_os = "linux")]
use linux_raw_sys::general as uapi;
#[cfg(target_os = "android")]
use ndk_sys as uapi;

pub(super) struct Fixture {
    reader: Option<OwnedFd>,
    writer: OwnedFd,
    previous_action: libc::sigaction,
    previous_mask: KernelMask,
}

impl Fixture {
    pub fn child(name: &str) -> bool {
        crate::runtime::tests::isolated(&format!("runtime::tests::control_nested::{name}"))
    }

    pub fn complete() -> ! {
        crate::runtime::tests::isolated_complete()
    }

    pub fn new() -> Self {
        let previous_mask = Self::birth_mask();
        let mut fds = [-1; 2];
        assert_eq!(
            unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) },
            0
        );
        let reader = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let writer = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        assert_eq!(
            unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_SETPIPE_SZ, 4096) },
            4096
        );
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        let mut previous_action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = Probe::handle as *const () as usize;
        action.sa_flags = libc::SA_SIGINFO;
        unsafe {
            libc::sigemptyset(&mut action.sa_mask); // SIGCHLD不得被旧TRAP mask屏蔽。
            assert_eq!(
                libc::sigaction(libc::SIGTRAP, &action, &mut previous_action),
                0
            );
        }
        Self {
            reader: Some(reader),
            writer,
            previous_action,
            previous_mask,
        }
    }

    pub fn bind(&mut self, current: &mut ExecutionThread) {
        let reader = self.reader.take().unwrap();
        let raw = reader.as_raw_fd();
        Probe::configure(raw, self.writer.as_raw_fd());
        current.bind_interrupt(reader).unwrap();
        let mut owner: uapi::f_owner_ex = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::fcntl(raw, uapi::F_GETOWN_EX as i32, &mut owner) },
            0
        );
        assert_eq!(owner.type_, uapi::F_OWNER_TID as i32);
        assert_eq!(owner.pid, rustix::thread::gettid().as_raw_pid());
        assert_eq!(
            unsafe { libc::fcntl(raw, uapi::F_GETSIG as i32) },
            libc::SIGCHLD
        );
        let flags = unsafe { libc::fcntl(raw, libc::F_GETFL) };
        assert!(flags >= 0, "{:?}", io::Error::last_os_error());
        assert_eq!(
            flags & (libc::O_NONBLOCK | libc::O_ASYNC),
            libc::O_NONBLOCK | libc::O_ASYNC
        );
        let descriptor = unsafe { libc::fcntl(raw, libc::F_GETFD) };
        assert!(descriptor >= 0, "{:?}", io::Error::last_os_error());
        assert_ne!(descriptor & libc::FD_CLOEXEC, 0);
        assert_eq!(unsafe { libc::fcntl(raw, libc::F_GETPIPE_SZ) }, 4096);
        eprintln!(
            "nested-control reader={raw} owner_type={} owner_tid={} flags={flags:#x} capacity=4096 signal=SIGCHLD",
            owner.type_, owner.pid
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // caller已先停/join sender并销毁ExecutionThread（解除receiver内核引用）。
        Probe::entry(0);
        unsafe {
            assert_eq!(
                libc::sigaction(libc::SIGTRAP, &self.previous_action, std::ptr::null_mut()),
                0
            );
        }
        self.restore_mask();
    }
}
