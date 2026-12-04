use super::*;

impl Fixture {
    pub(super) fn initialize_queue(&self) {
        self.memory
            .word(Q_FILE + CONTEXT_QUEUE_NUM_THREADS_TO_WAKEUP_OFFSET as u64)
            .store(1, Ordering::Relaxed);
        self.memory
            .word(Q_FILE + CONTEXT_QUEUE_FAST_PATH_DISABLED_OFFSET as u64)
            .store(1, Ordering::Relaxed);
        for index in 0..SYSTRAP_MAX_CONTEXT_QUEUE_ENTRIES {
            self.memory
                .wide(
                    Q_FILE
                        + CONTEXT_QUEUE_RINGBUFFER_OFFSET as u64
                        + u64::from(index) * CONTEXT_QUEUE_RINGBUFFER_ELEMENT_SIZE as u64,
                )
                .store(u64::from(SYSTRAP_INVALID_CONTEXT_ID), Ordering::Relaxed);
        }
    }

    pub fn tc_word(&self, offset: usize) -> &AtomicU32 {
        self.tc_word_cid(CID, offset)
    }

    pub fn tc_word_cid(&self, cid: u32, offset: usize) -> &AtomicU32 {
        self.memory.word(
            CTX_FILE
                + u64::from(cid) * SYSMSG__ALLOCATED_SIZEOF_THREAD_CONTEXT_STRUCT as u64
                + offset as u64,
        )
    }

    pub fn enqueue(&self, frame: &Frame, interrupted: bool) {
        self.enqueue_cid(CID, frame, interrupted);
    }

    pub fn enqueue_cid(&self, cid: u32, frame: &Frame, interrupted: bool) {
        self.write_frame_cid(cid, frame);
        self.tc_word_cid(cid, THREAD_CONTEXT_THREAD_ID_OFFSET)
            .store(SYSTRAP_INVALID_THREAD_ID, Ordering::Relaxed);
        self.tc_word_cid(cid, THREAD_CONTEXT_INTERRUPT_OFFSET)
            .store(u32::from(interrupted), Ordering::Relaxed);
        self.tc_word_cid(cid, THREAD_CONTEXT_SENTRY_FAST_PATH_OFFSET)
            .store(0, Ordering::Relaxed);
        self.tc_word_cid(cid, THREAD_CONTEXT_STATE_OFFSET)
            .store(SYSMSG__CONTEXT_STATE_NONE, Ordering::Release);
        self.memory
            .word(Q_FILE + CONTEXT_QUEUE_NUM_ACTIVE_CONTEXTS_OFFSET as u64)
            .fetch_add(1, Ordering::SeqCst);
        let index = self
            .memory
            .word(Q_FILE + CONTEXT_QUEUE_END_OFFSET as u64)
            .fetch_add(1, Ordering::SeqCst);
        self.memory
            .wide(
                Q_FILE
                    + CONTEXT_QUEUE_RINGBUFFER_OFFSET as u64
                    + u64::from(index % SYSTRAP_MAX_CONTEXT_QUEUE_ENTRIES)
                        * CONTEXT_QUEUE_RINGBUFFER_ELEMENT_SIZE as u64,
            )
            .store(
                (u64::from(index) << SYSTRAP_CONTEXT_QUEUE_INDEX_SHIFT) | u64::from(cid),
                Ordering::SeqCst,
            );
        let wake = self
            .memory
            .word(Q_FILE + CONTEXT_QUEUE_NUM_THREADS_TO_WAKEUP_OFFSET as u64);
        wake.fetch_add(1, Ordering::SeqCst);
        assert!(
            unsafe { libc::syscall(libc::SYS_futex, wake.as_ptr(), libc::FUTEX_WAKE, 1u32) } >= 0
        );
    }

    pub fn completed(&self, timeout: Duration) -> u32 {
        self.completed_cid(CID, timeout)
    }

    pub fn completed_cid(&self, cid: u32, timeout: Duration) -> u32 {
        let state = self.tc_word_cid(cid, THREAD_CONTEXT_STATE_OFFSET);
        let deadline = Instant::now() + timeout;
        while state.load(Ordering::Acquire) == SYSMSG__CONTEXT_STATE_NONE {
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
                    SYSMSG__CONTEXT_STATE_NONE,
                    &timeout,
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
        state.load(Ordering::Acquire)
    }

    pub fn loop_started(&self, value: u64) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while self.extra.wide(2 * PAGE).load(Ordering::Acquire) != value {
            assert!(
                Instant::now() < deadline,
                "Hosted guest did not publish loop marker {value}"
            );
            assert_eq!(
                self.tc_word(THREAD_CONTEXT_STATE_OFFSET)
                    .load(Ordering::Acquire),
                SYSMSG__CONTEXT_STATE_NONE
            );
            thread::yield_now();
        }
        assert_eq!(
            self.tc_word(THREAD_CONTEXT_STATE_OFFSET)
                .load(Ordering::Acquire),
            SYSMSG__CONTEXT_STATE_NONE
        );
    }

    pub fn stopped_counts(&self) {
        for offset in [
            CONTEXT_QUEUE_NUM_ACTIVE_THREADS_OFFSET,
            CONTEXT_QUEUE_NUM_SPINNING_THREADS_OFFSET,
            CONTEXT_QUEUE_NUM_ACTIVE_CONTEXTS_OFFSET,
        ] {
            assert_eq!(
                self.memory
                    .word(Q_FILE + offset as u64)
                    .load(Ordering::Acquire),
                0
            );
        }
        assert_eq!(
            self.memory
                .word(
                    STACK_FILE
                        + SYSMSG__MSG_OFFSET_FROM_SHARED_STACK as u64
                        + MSG_STATE_OFFSET as u64,
                )
                .load(Ordering::Acquire),
            SYSMSG__THREAD_STATE_ASLEEP
        );
    }
}
