use super::*;
use std::{sync::atomic::AtomicU64, time::Instant};

#[derive(Clone, Copy)]
pub(super) struct Peer {
    base: u64,
}

impl Peer {
    pub fn at(base: u64) -> Self {
        Self { base }
    }

    pub fn state(&self) -> &AtomicU32 {
        unsafe { &*((self.base as usize + abi::SYSCALL_SENTRY_MESSAGE_STATE_OFFSET) as *const _) }
    }

    pub fn result(&self) -> &AtomicU64 {
        unsafe {
            &*((self.base as usize + PAGE as usize + abi::SYSCALL_STUB_MESSAGE_RET_OFFSET)
                as *const _)
        }
    }

    pub fn bytes(&self) -> [u8; 2 * PAGE as usize] {
        // 无服务线程、无新请求时核完整页，不读取正在更新的普通 payload。
        unsafe { (self.base as *const [u8; 2 * PAGE as usize]).read_volatile() }
    }

    pub fn publish(&self, number: u64, arguments: [u64; 6]) -> u32 {
        unsafe {
            ((self.base as usize + abi::SYSCALL_SENTRY_MESSAGE_SYSNO_OFFSET) as *mut u64)
                .write_volatile(number);
            for (index, value) in arguments.into_iter().enumerate() {
                ((self.base as usize
                    + abi::SYSCALL_SENTRY_MESSAGE_ARGS_OFFSET
                    + index * abi::SYSCALL_SENTRY_MESSAGE_ARGS_ELEMENT_SIZE)
                    as *mut u64)
                    .write_volatile(value);
            }
        }
        let sequence = self.state().fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        self.futex(libc::FUTEX_WAKE, 1, std::ptr::null()).unwrap();
        sequence
    }

    pub fn wait(&self, sequence: u32, timeout: Duration) -> io::Result<u64> {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let timeout = libc::timespec {
                tv_sec: remaining.as_secs() as libc::time_t,
                tv_nsec: remaining.subsec_nanos() as libc::c_long,
            };
            match self.futex(libc::FUTEX_WAIT, sequence, &timeout) {
                Ok(_) => return Ok(self.result().load(Ordering::Acquire)),
                Err(error) if matches!(error.raw_os_error(), Some(libc::EINTR | libc::EAGAIN)) => {}
                Err(error) => return Err(error),
            }
        }
    }

    fn futex(
        &self,
        operation: i32,
        value: u32,
        timeout: *const libc::timespec,
    ) -> io::Result<usize> {
        let result = unsafe {
            libc::syscall(
                libc::SYS_futex,
                self.state().as_ptr(),
                operation,
                value,
                timeout,
            )
        };
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(result as usize)
        }
    }
}
