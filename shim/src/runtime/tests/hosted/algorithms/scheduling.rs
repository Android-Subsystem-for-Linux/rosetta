//! 两个真实TID同核/nice；线程CPU时钟不使用进程累计时间。

use super::*;

pub(super) fn pin(cpu: usize, tid: i32) {
    assert!(cpu < libc::CPU_SETSIZE);
    let mut set = unsafe { std::mem::zeroed::<libc::cpu_set_t>() };
    unsafe {
        libc::CPU_ZERO(&mut set);
        libc::CPU_SET(cpu, &mut set);
        assert_eq!(
            libc::sched_setaffinity(tid, size_of_val(&set), &set),
            0,
            "pin TID {tid}: {}",
            io::Error::last_os_error()
        );
    }
    verify(cpu, tid);
}

pub(super) fn verify(cpu: usize, tid: i32) {
    let mut actual = unsafe { std::mem::zeroed::<libc::cpu_set_t>() };
    unsafe {
        assert_eq!(
            libc::sched_getaffinity(tid, size_of_val(&actual), &mut actual),
            0
        );
        assert_eq!(libc::CPU_COUNT(&actual), 1);
        assert!(libc::CPU_ISSET(cpu, &actual));
        assert_eq!(libc::getpriority(libc::PRIO_PROCESS, tid as u32), 0);
    }
}

pub(super) fn processor(tid: i32) -> i32 {
    let stat = std::fs::read_to_string(format!("/proc/self/task/{tid}/stat")).unwrap();
    stat.rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .nth(36)
        .unwrap()
        .parse()
        .unwrap()
}

pub(super) fn cpu_ns(tid: i32) -> u64 {
    // Linux CPUCLOCK_SCHED | CPUCLOCK_PERTHREAD_MASK，绑定实际TID。
    let clock = (!tid).wrapping_shl(3) | 6;
    let mut value = unsafe { std::mem::zeroed::<libc::timespec>() };
    assert_eq!(unsafe { libc::clock_gettime(clock, &mut value) }, 0);
    value.tv_sec as u64 * 1_000_000_000 + value.tv_nsec as u64
}
