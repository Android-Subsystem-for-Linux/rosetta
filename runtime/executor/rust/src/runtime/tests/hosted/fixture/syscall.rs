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
        memory.write(
            MAPPING_REQUEST_OFFSET + MAPPING_REQUEST_SYSNO_OFFSET as u64,
            number as u64,
        );
        for (index, value) in arguments.into_iter().enumerate() {
            memory.write(
                MAPPING_REQUEST_OFFSET
                    + (MAPPING_REQUEST_ARGS_OFFSET + index * MAPPING_REQUEST_ARGS_ELEMENT_SIZE)
                        as u64,
                value,
            );
        }
        let req_seq = memory.word(MAPPING_REQUEST_OFFSET + MAPPING_REQUEST_REQ_SEQ_OFFSET as u64);
        let cur = req_seq.load(Ordering::Relaxed);
        let mut sequence = (cur.wrapping_add(1)) & MAPPING_SEQ_MASK;
        if sequence == 0 {
            sequence = 1;
        }
        req_seq.store(sequence, Ordering::Release);
        assert!(
            unsafe { libc::syscall(libc::SYS_futex, req_seq.as_ptr(), libc::FUTEX_WAKE, 1u32) }
                >= 0
        );
        let ack_seq = memory.word(MAPPING_REPLY_OFFSET + MAPPING_REPLY_ACK_SEQ_OFFSET as u64);
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let ack = ack_seq.load(Ordering::Acquire);
            assert_eq!(ack & MAPPING_DEAD_BIT, 0, "hosted mapping channel dead");
            if (ack & MAPPING_SEQ_MASK) == sequence {
                return memory
                    .wide(MAPPING_REPLY_OFFSET + MAPPING_REPLY_RET_OFFSET as u64)
                    .load(Ordering::Acquire) as i64;
            }
            let waiting = ack | MAPPING_SENTRY_WAITING;
            if ack & MAPPING_SENTRY_WAITING == 0
                && ack_seq
                    .compare_exchange(ack, waiting, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
            {
                continue;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "hosted syscall {number} timed out waiting for ack={sequence}"
            );
            let ts = libc::timespec {
                tv_sec: remaining.as_secs() as _,
                tv_nsec: remaining.subsec_nanos() as _,
            };
            let result = unsafe {
                libc::syscall(
                    libc::SYS_futex,
                    ack_seq.as_ptr(),
                    libc::FUTEX_WAIT,
                    waiting,
                    &ts,
                )
            };
            if result < 0 {
                let error = io::Error::last_os_error();
                assert!(
                    matches!(error.raw_os_error(), Some(libc::EINTR | libc::EAGAIN)),
                    "hosted syscall {number}: {error}"
                );
            }
        }
    }
}
