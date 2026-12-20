use super::*;

impl Fixture {
    pub(super) fn initialize_queue(memory: &Memory) {
        memory
            .word(DISPATCH_QUEUE_OFFSET + DISPATCH_QUEUE_FAST_PATH_DISABLED_OFFSET as u64)
            .store(1, Ordering::Relaxed);
        for index in 0..MAX_CONTEXT_SLOTS {
            memory
                .wide(
                    DISPATCH_QUEUE_OFFSET
                        + DISPATCH_QUEUE_RING_OFFSET as u64
                        + u64::from(index) * DISPATCH_QUEUE_RING_ELEMENT_SIZE as u64,
                )
                .store(u64::from(INVALID_CONTEXT_ID), Ordering::Relaxed);
        }
    }

    pub fn tc_word(&self, offset: usize) -> &AtomicU32 {
        self.tc_word_cid(CID, offset)
    }

    pub fn tc_word_cid(&self, cid: u32, offset: usize) -> &AtomicU32 {
        self.memory
            .word(CONTEXT_SLOTS_OFFSET + u64::from(cid) * CONTEXT_SLOT_STRIDE + offset as u64)
    }

    pub fn enqueue(&self, frame: &Frame, interrupted: bool) {
        self.enqueue_cid(CID, frame, interrupted);
    }

    pub fn enqueue_cid(&self, cid: u32, frame: &Frame, interrupted: bool) {
        self.write_frame_cid(cid, frame);
        self.tc_word_cid(cid, CONTEXT_SLOT_OWNER_TID_OFFSET)
            .store(INVALID_THREAD_ID, Ordering::Relaxed);
        self.tc_word_cid(cid, CONTEXT_SLOT_FLAGS_OFFSET)
            .store(FLAG_FP_DIRTY, Ordering::Relaxed);
        self.tc_word_cid(cid, CONTEXT_SLOT_INTERRUPT_OFFSET)
            .store(u32::from(interrupted), Ordering::Relaxed);
        self.tc_word_cid(cid, CONTEXT_SLOT_DOORBELL_OFFSET)
            .store(DOORBELL_RUN_QUEUED, Ordering::Release);
        let index = self
            .memory
            .word(DISPATCH_QUEUE_OFFSET + DISPATCH_QUEUE_TAIL_OFFSET as u64)
            .fetch_add(1, Ordering::SeqCst);
        self.memory
            .wide(
                DISPATCH_QUEUE_OFFSET
                    + DISPATCH_QUEUE_RING_OFFSET as u64
                    + u64::from(index % MAX_CONTEXT_SLOTS)
                        * DISPATCH_QUEUE_RING_ELEMENT_SIZE as u64,
            )
            .store(
                (u64::from(index) << RING_INDEX_SHIFT) | u64::from(cid),
                Ordering::SeqCst,
            );
        if self
            .memory
            .word(DISPATCH_QUEUE_OFFSET + DISPATCH_QUEUE_SLEEPING_THREADS_OFFSET as u64)
            .load(Ordering::SeqCst)
            > 0
        {
            let wake = self
                .memory
                .word(DISPATCH_QUEUE_OFFSET + DISPATCH_QUEUE_WAKE_SEQ_OFFSET as u64);
            wake.fetch_add(1, Ordering::Release);
            assert!(
                unsafe { libc::syscall(libc::SYS_futex, wake.as_ptr(), libc::FUTEX_WAKE, 1u32) }
                    >= 0
            );
        }
    }

    pub fn completed(&self, timeout: Duration) -> u32 {
        self.completed_cid(CID, timeout)
    }

    pub fn completed_cid(&self, cid: u32, timeout: Duration) -> u32 {
        let doorbell = self.tc_word_cid(cid, CONTEXT_SLOT_DOORBELL_OFFSET);
        let deadline = Instant::now() + timeout;
        loop {
            let cur = doorbell.load(Ordering::Acquire);
            let state = cur & DOORBELL_STATE_MASK;
            if state != DOORBELL_RUN_QUEUED {
                return state;
            }
            let waiting = cur | DOORBELL_WAIT_BIT;
            if cur & DOORBELL_WAIT_BIT == 0
                && doorbell
                    .compare_exchange(cur, waiting, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
            {
                continue;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "Hosted TC completion timed out");
            let ts = libc::timespec {
                tv_sec: remaining.as_secs() as _,
                tv_nsec: remaining.subsec_nanos() as _,
            };
            let result = unsafe {
                libc::syscall(
                    libc::SYS_futex,
                    doorbell.as_ptr(),
                    libc::FUTEX_WAIT,
                    waiting,
                    &ts,
                )
            };
            if result < 0 {
                let error = io::Error::last_os_error();
                assert!(
                    matches!(error.raw_os_error(), Some(libc::EINTR | libc::EAGAIN)),
                    "Hosted TC completion: {error}"
                );
            }
        }
    }

    pub fn loop_started(&self, value: u64) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while self.extra.wide(2 * PAGE).load(Ordering::Acquire) != value {
            assert!(
                Instant::now() < deadline,
                "Hosted guest did not publish loop marker {value}"
            );
            assert_eq!(
                self.tc_word(CONTEXT_SLOT_DOORBELL_OFFSET)
                    .load(Ordering::Acquire)
                    & DOORBELL_STATE_MASK,
                DOORBELL_RUN_QUEUED
            );
            thread::yield_now();
        }
        assert_eq!(
            self.tc_word(CONTEXT_SLOT_DOORBELL_OFFSET)
                .load(Ordering::Acquire)
                & DOORBELL_STATE_MASK,
            DOORBELL_RUN_QUEUED
        );
    }

    pub fn stopped_counts(&self) {
        assert_eq!(
            self.memory
                .word(DISPATCH_QUEUE_OFFSET + DISPATCH_QUEUE_SLEEPING_THREADS_OFFSET as u64)
                .load(Ordering::Acquire),
            0
        );
        assert_eq!(
            self.memory
                .word(DISPATCH_QUEUE_OFFSET + DISPATCH_QUEUE_HEAD_OFFSET as u64)
                .load(Ordering::Acquire),
            self.memory
                .word(DISPATCH_QUEUE_OFFSET + DISPATCH_QUEUE_TAIL_OFFSET as u64)
                .load(Ordering::Acquire)
        );
        assert_eq!(
            self.tc_word(CONTEXT_SLOT_OWNER_TID_OFFSET)
                .load(Ordering::Acquire),
            INVALID_THREAD_ID
        );
    }
}
