use super::*;

impl Peer {
    pub fn reserve(&self) -> u32 {
        self.word(CONTEXT_QUEUE_NUM_ACTIVE_CONTEXTS_OFFSET)
            .fetch_add(1, Ordering::SeqCst);
        self.word(CONTEXT_QUEUE_END_OFFSET)
            .fetch_add(1, Ordering::SeqCst)
    }

    pub fn release(&self, index: u32, id: u32) {
        self.slot(index).store(
            (u64::from(index) << SYSTRAP_CONTEXT_QUEUE_INDEX_SHIFT) | u64::from(id),
            Ordering::SeqCst,
        );
    }

    pub fn enqueue(&self, id: u32) -> u32 {
        let index = self.reserve();
        self.release(index, id);
        index
    }

    pub fn kick(&self) {
        self.word(CONTEXT_QUEUE_NUM_THREADS_TO_WAKEUP_OFFSET)
            .fetch_add(1, Ordering::SeqCst);
        let result = unsafe {
            libc::syscall(
                libc::SYS_futex,
                self.word(CONTEXT_QUEUE_NUM_THREADS_TO_WAKEUP_OFFSET)
                    .as_ptr(),
                libc::FUTEX_WAKE,
                1,
            )
        };
        assert!(result >= 0, "{:?}", io::Error::last_os_error());
    }

    pub fn counts(&self, active: u32, spinning: u32, contexts: u32) {
        assert_eq!(
            self.word(CONTEXT_QUEUE_NUM_ACTIVE_THREADS_OFFSET)
                .load(Ordering::Acquire),
            active
        );
        assert_eq!(
            self.word(CONTEXT_QUEUE_NUM_SPINNING_THREADS_OFFSET)
                .load(Ordering::Acquire),
            spinning
        );
        assert_eq!(
            self.word(CONTEXT_QUEUE_NUM_ACTIVE_CONTEXTS_OFFSET)
                .load(Ordering::Acquire),
            contexts
        );
    }

    pub fn wait_value(&self, offset: usize, value: u32) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.word(offset).load(Ordering::Acquire) != value {
            assert!(
                Instant::now() < deadline,
                "queue word {offset} did not reach {value}"
            );
            thread::yield_now();
        }
    }

    pub fn wait_message(&self, id: u32, state: u32) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.msg_word(id, MSG_STATE_OFFSET).load(Ordering::Acquire) != state {
            assert!(
                Instant::now() < deadline,
                "message did not reach state {state}"
            );
            thread::yield_now();
        }
    }
}
