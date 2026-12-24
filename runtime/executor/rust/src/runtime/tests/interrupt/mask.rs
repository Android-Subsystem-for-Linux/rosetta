//! Cold per-helper policy, matching the dedicated execution-thread prerequisite.
use super::*;

const MANAGED: [i32; 6] = [
    libc::SIGSEGV,
    libc::SIGBUS,
    libc::SIGILL,
    libc::SIGFPE,
    libc::SIGTRAP,
    libc::SIGCHLD,
];

pub(in crate::runtime::tests) fn install() -> u64 {
    let mut desired: libc::sigset_t = unsafe { std::mem::zeroed() };
    assert_eq!(unsafe { libc::sigfillset(&mut desired) }, 0);
    for signal in MANAGED.into_iter().chain([libc::SIGKILL, libc::SIGSTOP]) {
        assert_eq!(unsafe { libc::sigdelset(&mut desired, signal) }, 0);
    }
    let error = unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &desired, std::ptr::null_mut()) };
    assert_eq!(
        error,
        0,
        "cold dedicated-thread signal mask: {}",
        io::Error::from_raw_os_error(error)
    );
    bits(&desired)
}

pub(in crate::runtime::tests) fn verify(requested: u64) -> (u64, i32) {
    let mut current: libc::sigset_t = unsafe { std::mem::zeroed() };
    let error = unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut current) };
    assert_eq!(error, 0);
    let effective = bits(&current);
    let first_rt = libc::SIGRTMIN();
    assert!(
        (linux_raw_sys::general::SIGRTMIN as i32..=linux_raw_sys::general::_NSIG as i32)
            .contains(&first_rt)
    );
    let reserved = (linux_raw_sys::general::SIGRTMIN as i32..first_rt)
        .fold(0u64, |mask, signal| mask | (1 << (signal - 1)));
    for signal in MANAGED.into_iter().chain([libc::SIGKILL, libc::SIGSTOP]) {
        assert_eq!(
            effective & (1 << (signal - 1)),
            0,
            "required unblocked signal {signal}"
        );
    }
    for signal in 1..=linux_raw_sys::general::_NSIG as i32 {
        if !MANAGED.contains(&signal)
            && signal != libc::SIGKILL
            && signal != libc::SIGSTOP
            && !(linux_raw_sys::general::SIGRTMIN as i32..first_rt).contains(&signal)
        {
            assert_ne!(
                effective & (1 << (signal - 1)),
                0,
                "ordinary asynchronous signal {signal} must be blocked"
            );
        }
    }
    assert_eq!(
        requested & !effective & !reserved,
        0,
        "ordinary requested signals were not blocked"
    );
    assert_eq!(
        effective & !requested,
        0,
        "unexpected extra blocked signals"
    );
    eprintln!(
        "native helper mask requested={requested:#018x} effective={effective:#018x} libc_internal_unblocked={:#018x} libc_rtmin={first_rt}; reserved internal signals are not claimed blocked",
        requested & !effective
    );
    (effective, first_rt)
}

fn bits(set: &libc::sigset_t) -> u64 {
    (1..=linux_raw_sys::general::_NSIG as i32).fold(0, |value, signal| {
        let member = unsafe { libc::sigismember(set, signal) };
        assert!(member >= 0);
        value | ((member as u64) << (signal - 1))
    })
}
