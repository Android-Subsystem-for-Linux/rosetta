use crate::runtime::RunControl;
use std::{io, ptr, sync::atomic::AtomicU32};

pub(super) fn wait(state: &AtomicU32, expected: u32) -> io::Result<()> {
    let result = unsafe {
        libc::syscall(
            libc::SYS_futex,
            state.as_ptr(),
            libc::FUTEX_WAIT,
            expected,
            ptr::null::<libc::timespec>(),
        )
    };
    outcome(result).map(|_| ())
}

pub(super) fn wake(state: &AtomicU32) -> io::Result<usize> {
    let result = unsafe { libc::syscall(libc::SYS_futex, state.as_ptr(), libc::FUTEX_WAKE, 1u32) };
    outcome(result)
}

pub(super) fn wake_if(
    state: &AtomicU32,
    control: &RunControl,
    delivered: u32,
) -> io::Result<usize> {
    // 非 PI CMP_REQUEUE 的比较与 wake 在同一 futex 锁内。requeue 数为零，
    // 第二地址仍须有效且对齐；两个用户 word 均只读，不改变任何协议状态。
    let result = unsafe {
        libc::syscall(
            libc::SYS_futex,
            state.as_ptr(),
            libc::FUTEX_CMP_REQUEUE,
            1u32,
            0usize,
            control.word().as_ptr(),
            delivered,
        )
    };
    outcome(result)
}

fn outcome(result: libc::c_long) -> io::Result<usize> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result as usize)
    }
}
