use super::*;

impl Peer {
    pub fn reserve(&self) -> u32 {
        self.word(DISPATCH_QUEUE_TAIL_OFFSET)
            .fetch_add(1, Ordering::SeqCst)
    }

    pub fn release(&self, index: u32, id: u32) {
        self.slot(index).store(
            (u64::from(index) << RING_INDEX_SHIFT) | u64::from(id),
            Ordering::SeqCst,
        );
    }

    pub fn enqueue(&self, id: u32) -> u32 {
        let index = self.reserve();
        self.release(index, id);
        index
    }

    pub fn kick(&self) {
        let wake = self.word(DISPATCH_QUEUE_WAKE_SEQ_OFFSET);
        wake.fetch_add(1, Ordering::Release);
        let result = unsafe { libc::syscall(libc::SYS_futex, wake.as_ptr(), libc::FUTEX_WAKE, 1) };
        assert!(result >= 0, "{:?}", io::Error::last_os_error());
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

    pub fn wait_doorbell(&self, id: u32, expected_state: u32) -> u32 {
        let deadline = Instant::now() + Duration::from_secs(2);
        let word = self.tc_word(id, CONTEXT_SLOT_DOORBELL_OFFSET);
        loop {
            let cur = word.load(Ordering::Acquire);
            if (cur & DOORBELL_STATE_MASK) == expected_state {
                return cur;
            }
            assert!(
                Instant::now() < deadline,
                "slot {id} doorbell did not reach {expected_state} (cur={cur:#x})"
            );
            thread::yield_now();
        }
    }
}
