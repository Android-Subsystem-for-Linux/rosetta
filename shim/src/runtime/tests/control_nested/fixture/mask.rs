use super::*;

impl Fixture {
    pub(super) fn birth_mask() -> KernelMask {
        let managed = [
            libc::SIGSEGV,
            libc::SIGBUS,
            libc::SIGILL,
            libc::SIGFPE,
            libc::SIGTRAP,
            libc::SIGCHLD,
        ];
        let mut mask = KernelMask { sig: [!0] };
        for signal in managed {
            mask.sig[0] &= !(1 << (signal - 1));
        }
        let mut previous = KernelMask { sig: [0] };
        // libc wrapper会保留内部RT信号。此受控loop须按内核真实mask冷装，
        // 复用已有UAPI类型而非另一份C结构；不把这一步塞进每次run。
        assert_eq!(
            unsafe {
                libc::syscall(
                    libc::SYS_rt_sigprocmask,
                    libc::SIG_SETMASK,
                    &mask as *const KernelMask,
                    &mut previous as *mut KernelMask,
                    size_of::<KernelMask>(),
                )
            },
            0
        );
        let mut actual = KernelMask { sig: [0] };
        assert_eq!(
            unsafe {
                libc::syscall(
                    libc::SYS_rt_sigprocmask,
                    libc::SIG_SETMASK,
                    std::ptr::null::<KernelMask>(),
                    &mut actual as *mut KernelMask,
                    size_of::<KernelMask>(),
                )
            },
            0
        );
        for signal in 1..=size_of::<KernelMask>() as i32 * 8 {
            let blocked = actual.sig[0] & (1 << (signal - 1)) != 0;
            let expected =
                !managed.contains(&signal) && !matches!(signal, libc::SIGKILL | libc::SIGSTOP);
            assert_eq!(blocked, expected, "native signal mask {signal}");
        }
        previous
    }

    pub(super) fn restore_mask(&self) {
        assert_eq!(
            unsafe {
                libc::syscall(
                    libc::SYS_rt_sigprocmask,
                    libc::SIG_SETMASK,
                    &self.previous_mask as *const KernelMask,
                    std::ptr::null_mut::<KernelMask>(),
                    size_of::<KernelMask>(),
                )
            },
            0
        );
    }
}
