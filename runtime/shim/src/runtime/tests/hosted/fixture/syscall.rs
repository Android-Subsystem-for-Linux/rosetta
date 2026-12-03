use super::*;

impl Fixture {
    pub fn request(&self, number: libc::c_long, args: [u64; 6]) -> i64 {
        Self::raw_request(&self.memory, number, args)
    }

    pub fn map(
        &self,
        address: u64,
        length: u64,
        protection: i32,
        fd: u64,
        offset: u64,
        anonymous: bool,
    ) {
        Self::raw_map(
            &self.memory,
            address,
            length,
            protection,
            fd,
            offset,
            anonymous,
        );
    }

    pub(super) fn raw_map(
        memory: &Memory,
        address: u64,
        length: u64,
        protection: i32,
        fd: u64,
        offset: u64,
        anonymous: bool,
    ) {
        let flags = libc::MAP_FIXED
            | if anonymous {
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS
            } else {
                libc::MAP_SHARED
            };
        assert_eq!(
            Self::raw_request(
                memory,
                libc::SYS_mmap,
                [address, length, protection as u64, flags as u64, fd, offset]
            ),
            address as i64
        );
    }

    fn raw_request(memory: &Memory, number: libc::c_long, arguments: [u64; 6]) -> i64 {
        memory.write(SYSCALL_SENTRY_MESSAGE_SYSNO_OFFSET as u64, number as u64);
        for (index, value) in arguments.into_iter().enumerate() {
            memory.write(
                (SYSCALL_SENTRY_MESSAGE_ARGS_OFFSET
                    + index * SYSCALL_SENTRY_MESSAGE_ARGS_ELEMENT_SIZE) as u64,
                value,
            );
        }
        let state = memory.word(SYSCALL_SENTRY_MESSAGE_STATE_OFFSET as u64);
        let sequence = state.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        assert!(
            unsafe { libc::syscall(libc::SYS_futex, state.as_ptr(), libc::FUTEX_WAKE, 1u32) } >= 0
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let timeout = libc::timespec {
                tv_sec: remaining.as_secs() as _,
                tv_nsec: remaining.subsec_nanos() as _,
            };
            let result = unsafe {
                libc::syscall(
                    libc::SYS_futex,
                    state.as_ptr(),
                    libc::FUTEX_WAIT,
                    sequence,
                    &timeout,
                )
            };
            if result >= 0 {
                return memory
                    .wide(PAGE + SYSCALL_STUB_MESSAGE_RET_OFFSET as u64)
                    .load(Ordering::Acquire) as i64;
            }
            let error = io::Error::last_os_error();
            assert!(
                matches!(error.raw_os_error(), Some(libc::EINTR | libc::EAGAIN)),
                "hosted syscall {number}: {error}"
            );
        }
    }
}
