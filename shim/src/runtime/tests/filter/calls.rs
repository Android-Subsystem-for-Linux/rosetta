mod deny;
mod memory;

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Call {
    pub value: libc::c_long,
    pub errno: i32,
}

impl Call {
    pub fn invoke(number: libc::c_long, args: [u64; 6]) -> Self {
        let value =
            unsafe { libc::syscall(number, args[0], args[1], args[2], args[3], args[4], args[5]) };
        let errno = if value == -1 {
            io::Error::last_os_error().raw_os_error().unwrap()
        } else {
            0
        };
        Self { value, errno }
    }

    pub fn success(self, value: libc::c_long) {
        assert_eq!(self, Self { value, errno: 0 });
    }

    pub fn denied(self) {
        assert_eq!(
            self,
            Self {
                value: -1,
                errno: libc::EPERM
            }
        );
    }

    pub fn process() -> u64 {
        unsafe { libc::getpid() as u64 }
    }

    pub fn tid() -> u64 {
        let value = Self::invoke(libc::SYS_gettid, [0; 6]);
        assert!(value.value > 0 && value.errno == 0, "{value:?}");
        value.value as u64
    }

    pub fn zero_write() -> Self {
        Self::invoke(
            libc::SYS_process_vm_writev,
            [Self::process(), 0, 0, 0, 0, 0],
        )
    }

    pub fn zero_read(process: u64) -> Self {
        Self::invoke(libc::SYS_process_vm_readv, [process, 0, 0, 0, 0, 0])
    }

    pub fn signal_zero(process: u64, tid: u64) -> Self {
        Self::invoke(libc::SYS_tgkill, [process, tid, 0, 0, 0, 0])
    }

    pub fn ordinary_paths() {
        use std::sync::atomic::AtomicU32;
        Self::invoke(libc::SYS_getpid, [0; 6]).success(Self::process() as libc::c_long);
        let word = AtomicU32::new(1);
        Self::invoke(
            libc::SYS_futex,
            [word.as_ptr() as u64, libc::FUTEX_WAKE as u64, 1, 0, 0, 0],
        )
        .success(0);
        let wait = Self::invoke(
            libc::SYS_futex,
            [word.as_ptr() as u64, libc::FUTEX_WAIT as u64, 0, 0, 0, 0],
        );
        assert_eq!(
            wait,
            Self {
                value: -1,
                errno: libc::EAGAIN
            }
        );
        let mut time: libc::timespec = unsafe { std::mem::zeroed() };
        Self::invoke(
            libc::SYS_clock_gettime,
            [
                libc::CLOCK_MONOTONIC as u64,
                (&mut time as *mut libc::timespec) as u64,
                0,
                0,
                0,
                0,
            ],
        )
        .success(0);
        assert!(time.tv_sec >= 0 && (0..1_000_000_000).contains(&time.tv_nsec));
    }
}
