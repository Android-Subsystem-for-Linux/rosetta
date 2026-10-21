use super::*;

impl Thread<'_> {
    pub(super) fn take_id(&mut self, stop: &AtomicU32) -> io::Result<Option<u32>> {
        let queue = self.queue;
        let start = queue.word(CONTEXT_QUEUE_START_OFFSET);
        let end = queue.word(CONTEXT_QUEUE_END_OFFSET);
        loop {
            if stop.load(Ordering::Acquire) != 0 {
                return Ok(None);
            }
            let index = start.load(Ordering::Acquire);
            if index == end.load(Ordering::Acquire) {
                return Ok(None);
            }
            let item = unsafe {
                &*queue
                    .queue
                    .as_ptr()
                    .add(
                        CONTEXT_QUEUE_RINGBUFFER_OFFSET
                            + (index % CONTEXTS) as usize * CONTEXT_QUEUE_RINGBUFFER_ELEMENT_SIZE,
                    )
                    .cast::<AtomicU64>()
            };
            let value = item.load(Ordering::Acquire);
            // producer 先增加 end，随后才发布完整 entry。这个窗口合法，
            // 不能跳过该票、提前 start++ 或把旧 stamp 当损坏。
            if value >> SYSTRAP_CONTEXT_QUEUE_INDEX_SHIFT != u64::from(index) {
                std::hint::spin_loop();
                continue;
            }
            if item
                .compare_exchange(
                    value,
                    u64::from(SYSTRAP_INVALID_CONTEXT_ID),
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_err()
            {
                continue;
            }
            let id = value as u32;
            if id == SYSTRAP_INVALID_CONTEXT_ID {
                continue;
            }
            start.fetch_add(1, Ordering::AcqRel);
            if id >= CONTEXTS {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid queued context id",
                ));
            }
            let context = unsafe { queue.contexts.as_ptr().add(id as usize * STRIDE) };
            let state: &AtomicU32 = unsafe { &*context.add(THREAD_CONTEXT_STATE_OFFSET).cast() };
            if state.load(Ordering::Acquire) != SYSMSG__CONTEXT_STATE_NONE {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "queued context is not runnable",
                ));
            }
            let logical = queue.logical_contexts + u64::from(id) * STRIDE as u64;
            unsafe {
                self.message
                    .as_ptr()
                    .add(MSG_CONTEXT_OFFSET)
                    .cast::<u64>()
                    .write_volatile(logical)
            };
            let owner: &AtomicU32 =
                unsafe { &*context.add(THREAD_CONTEXT_THREAD_ID_OFFSET).cast() };
            owner.store(self.id, Ordering::Release);
            let ack: &AtomicU64 = unsafe { &*context.add(THREAD_CONTEXT_ACKED_TIME_OFFSET).cast() };
            ack.store(ticks(), Ordering::Release);
            return Ok(Some(id));
        }
    }
}
