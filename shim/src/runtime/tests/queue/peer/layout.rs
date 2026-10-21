use super::*;

impl Peer {
    pub fn initialize(&self) {
        for offset in [
            CONTEXT_QUEUE_NUM_ACTIVE_THREADS_OFFSET,
            CONTEXT_QUEUE_NUM_SPINNING_THREADS_OFFSET,
            CONTEXT_QUEUE_NUM_ACTIVE_CONTEXTS_OFFSET,
            CONTEXT_QUEUE_NUM_AWAKE_CONTEXTS_OFFSET,
            CONTEXT_QUEUE_USED_FAST_PATH_OFFSET,
        ] {
            self.word(offset).store(0, Ordering::Relaxed);
        }
        self.word(CONTEXT_QUEUE_NUM_THREADS_TO_WAKEUP_OFFSET)
            .store(1, Ordering::Relaxed);
        self.word(CONTEXT_QUEUE_FAST_PATH_DISABLED_OFFSET)
            .store(1, Ordering::Relaxed);
        let index = u32::MAX.wrapping_sub(COUNT * 4);
        self.indices(index);
        for n in 0..COUNT {
            self.slot(n)
                .store(u64::from(SYSTRAP_INVALID_CONTEXT_ID), Ordering::Relaxed);
        }
        for id in 0..2 {
            self.initialize_msg(id, Fixture::msg(id));
        }
    }

    pub fn indices(&self, index: u32) {
        self.word(CONTEXT_QUEUE_START_OFFSET)
            .store(index, Ordering::SeqCst);
        self.word(CONTEXT_QUEUE_END_OFFSET)
            .store(index, Ordering::SeqCst);
    }

    pub fn initialize_msg(&self, id: u32, address: u64) {
        let base = self.base + address - STUB;
        unsafe {
            (base as *mut u8).write_bytes(0, MSG_SIZE);
            ((base + MSG_SELF_OFFSET as u64) as *mut u64).write_volatile(address);
            ((base + MSG_THREAD_ID_OFFSET as u64) as *mut u32).write_volatile(id);
        }
        unsafe { &*((base + MSG_STATE_OFFSET as u64) as *const AtomicU32) }
            .store(SYSMSG__THREAD_STATE_INITIALIZING, Ordering::Release);
    }
}
