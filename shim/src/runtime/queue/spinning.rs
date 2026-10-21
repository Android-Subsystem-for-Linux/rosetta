//! 执行端私有的 spinning FIFO；Go 不观察它的字段，不构成共享 ABI。
use super::ticks;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};

const SIZE: usize = 256;

pub(super) struct Spinners {
    length: AtomicU32,
    start: AtomicU32,
    end: AtomicU32,
    times: [AtomicU64; SIZE],
    reenqueue: [AtomicU8; SIZE],
}

impl Spinners {
    pub fn new() -> Self {
        Self {
            length: AtomicU32::new(0),
            start: AtomicU32::new(0),
            end: AtomicU32::new(0),
            times: std::array::from_fn(|_| AtomicU64::new(0)),
            reenqueue: std::array::from_fn(|_| AtomicU8::new(0)),
        }
    }

    pub fn push(&self, reenqueue: u8) -> bool {
        if reenqueue >= 2 {
            return false;
        }
        let length = self.length.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        if length > SIZE as u32 {
            self.length.fetch_sub(1, Ordering::AcqRel);
            return false;
        }
        let index = self.end.fetch_add(1, Ordering::AcqRel) as usize % SIZE;
        self.reenqueue[index].store(reenqueue, Ordering::Release);
        self.times[index].store(ticks(), Ordering::Release);
        true
    }

    pub fn pop(&self) {
        self.end.fetch_sub(1, Ordering::AcqRel);
        self.length.fetch_sub(1, Ordering::AcqRel);
    }

    /// timeout=0 强制归还一个票；超时票最多重新排一次，抑制 clock 偏差。
    pub fn remove_first(&self, timeout: u64) -> bool {
        let reenqueue;
        loop {
            let start = self.start.load(Ordering::Acquire);
            let index = start as usize % SIZE;
            let time = self.times[index].load(Ordering::Acquire);
            if time == 0 {
                std::hint::spin_loop();
                continue;
            }
            if ticks().wrapping_sub(time) < timeout {
                return false;
            }
            if start != self.start.load(Ordering::Acquire) {
                continue;
            }
            let count = self.reenqueue[index].load(Ordering::Acquire);
            if self.times[index]
                .compare_exchange(time, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                self.start.fetch_add(1, Ordering::AcqRel);
                reenqueue = count;
                break;
            }
        }
        self.length.fetch_sub(1, Ordering::AcqRel);
        timeout == 0 || !self.push(reenqueue + 1)
    }
}
