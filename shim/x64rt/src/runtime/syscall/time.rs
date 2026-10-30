//! 旧 alarm/time 到 A64 itimer/gettimeofday 的等价转换。
use super::{Result, call, copy_to_user};

pub(super) fn alarm(seconds: u64) -> Result {
    // SAFETY: itimerval 的标量字段允许零位模式；成功后由内核写回旧值。
    let mut previous: libc::itimerval = unsafe { core::mem::zeroed() };
    call(
        libc::SYS_getitimer,
        [
            libc::ITIMER_REAL as u64,
            &raw mut previous as u64,
            0,
            0,
            0,
            0,
        ],
    )?;
    let remaining = previous.it_value.tv_sec + i64::from(previous.it_value.tv_usec > 0);
    let next = libc::itimerval {
        it_interval: libc::timeval {
            tv_sec: 0,
            tv_usec: 0,
        },
        it_value: libc::timeval {
            tv_sec: (seconds as u32) as i64,
            tv_usec: 0,
        },
    };
    call(
        libc::SYS_setitimer,
        [libc::ITIMER_REAL as u64, &raw const next as u64, 0, 0, 0, 0],
    )?;
    Ok(remaining as u64)
}

pub(super) fn time(address: u64) -> Result {
    // SAFETY: timeval 的标量字段允许零位模式；成功后由内核写入当前时间。
    let mut now: libc::timeval = unsafe { core::mem::zeroed() };
    call(libc::SYS_gettimeofday, [&raw mut now as u64, 0, 0, 0, 0, 0])?;
    let seconds = now.tv_sec;
    if address != 0 {
        copy_to_user(address, &seconds.to_ne_bytes())?;
    }
    Ok(seconds as u64)
}
