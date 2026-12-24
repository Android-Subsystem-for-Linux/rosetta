use super::*;

impl Peer {
    pub fn initialize(&self) {
        for offset in [
            DISPATCH_QUEUE_SLEEPING_THREADS_OFFSET,
            DISPATCH_QUEUE_WAKE_SEQ_OFFSET,
        ] {
            self.word(offset).store(0, Ordering::Relaxed);
        }
        self.word(DISPATCH_QUEUE_FAST_PATH_DISABLED_OFFSET)
            .store(1, Ordering::Relaxed);
        let index = u32::MAX.wrapping_sub(COUNT * 4);
        self.indices(index);
        for n in 0..COUNT {
            self.slot(n)
                .store(u64::from(INVALID_CONTEXT_ID), Ordering::Relaxed);
        }
    }

    pub fn indices(&self, index: u32) {
        self.word(DISPATCH_QUEUE_HEAD_OFFSET)
            .store(index, Ordering::SeqCst);
        self.word(DISPATCH_QUEUE_TAIL_OFFSET)
            .store(index, Ordering::SeqCst);
    }
}
