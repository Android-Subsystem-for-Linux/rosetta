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

    pub fn req_seq(&self) -> &AtomicU32 {
        unsafe { &*((self.base as usize + abi::MAPPING_REQUEST_REQ_SEQ_OFFSET) as *const _) }
    }

    pub fn ack_seq(&self) -> &AtomicU32 {
        unsafe {
            &*((self.base as usize + ALIGN as usize + abi::MAPPING_REPLY_ACK_SEQ_OFFSET)
                as *const _)
        }
    }

    pub fn result(&self) -> &AtomicU64 {
        unsafe {
            &*((self.base as usize + ALIGN as usize + abi::MAPPING_REPLY_RET_OFFSET) as *const _)
        }
    }

    pub fn bytes(&self) -> Vec<u8> {
        // 无服务线程、无新请求时核完整协议槽，不读取正在更新的普通 payload。
        let len = (2 * ALIGN) as usize;
        let mut out = vec![0u8; len];
        for (index, slot) in out.iter_mut().enumerate() {
            *slot = unsafe { (self.base as *const u8).add(index).read_volatile() };
        }
        out
    }

    pub fn publish(&self, number: u64, arguments: [u64; 6]) -> u32 {
        unsafe {
            ((self.base as usize + abi::MAPPING_REQUEST_SYSNO_OFFSET) as *mut u64)
                .write_volatile(number);
            for (index, value) in arguments.into_iter().enumerate() {
                ((self.base as usize
                    + abi::MAPPING_REQUEST_ARGS_OFFSET
                    + index * abi::MAPPING_REQUEST_ARGS_ELEMENT_SIZE) as *mut u64)
                    .write_volatile(value);
            }
        }
        let cur = self.req_seq().load(Ordering::Relaxed);
        let next = (cur % abi::MAPPING_SEQ_MASK) + 1;
        self.req_seq().store(next, Ordering::Release);
        Self::futex(self.req_seq(), libc::FUTEX_WAKE, 1, std::ptr::null()).unwrap();
        next
    }

    pub fn wait(&self, sequence: u32, timeout: Duration) -> io::Result<u64> {
        let deadline = Instant::now() + timeout;
        loop {
            let ack = self.ack_seq().load(Ordering::Acquire);
            if ack & abi::MAPPING_SEQ_MASK == sequence {
                return Ok(self.result().load(Ordering::Acquire));
            }
            let wait_val = ack | abi::MAPPING_SENTRY_WAITING;
            if ack & abi::MAPPING_SENTRY_WAITING == 0
                && self
                    .ack_seq()
                    .compare_exchange(ack, wait_val, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
            {
                continue;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::from_raw_os_error(libc::ETIMEDOUT));
            }
            let ts = libc::timespec {
                tv_sec: remaining.as_secs() as libc::time_t,
                tv_nsec: remaining.subsec_nanos() as libc::c_long,
            };
            match Self::futex(self.ack_seq(), libc::FUTEX_WAIT, wait_val, &ts) {
                Ok(_) => {}
                Err(error) if matches!(error.raw_os_error(), Some(libc::EINTR | libc::EAGAIN)) => {}
                Err(error) => return Err(error),
            }
        }
    }

    fn futex(
        word: &AtomicU32,
        operation: i32,
        value: u32,
        timeout: *const libc::timespec,
    ) -> io::Result<usize> {
        let result =
            unsafe { libc::syscall(libc::SYS_futex, word.as_ptr(), operation, value, timeout) };
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(result as usize)
        }
    }
}
