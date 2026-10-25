//! x64 未对齐原子的进程内读写协调；产物只保存 NativeControl 偏移。
use crate::state::{ATOMIC_SLOT_COUNT, AtomicSync};
use std::{
    io,
    sync::atomic::{AtomicU32, Ordering},
};

static SHARED: AtomicSync = AtomicSync {
    writer: AtomicU32::new(0),
    readers: [const { AtomicU32::new(0) }; ATOMIC_SLOT_COUNT],
    high_water: AtomicU32::new(0),
    process: AtomicU32::new(0),
};
static ALLOCATED: [AtomicU32; ATOMIC_SLOT_COUNT] = [const { AtomicU32::new(0) }; ATOMIC_SLOT_COUNT];

pub(in crate::runtime) struct AtomicSlot {
    index: usize,
}

impl AtomicSlot {
    pub(in crate::runtime) fn acquire() -> io::Result<Self> {
        for (index, allocated) in ALLOCATED.iter().enumerate() {
            if allocated
                .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                SHARED.readers[index].store(0, Ordering::Release);
                SHARED
                    .high_water
                    .fetch_max(index as u32 + 1, Ordering::AcqRel);
                return Ok(Self { index });
            }
        }
        Err(io::Error::other("x64 atomic reader slots exhausted"))
    }

    /// fork 后只有调用线程存活；继承的其他线程读者/写者所有权必须作废。
    pub(in crate::runtime) fn enter(&self) {
        let process = std::process::id();
        let previous = SHARED.process.load(Ordering::Acquire);
        if previous == process || previous == 0 {
            if previous == 0 {
                SHARED.process.store(process, Ordering::Release);
            }
            return;
        }
        SHARED.process.store(process, Ordering::Release);
        SHARED.writer.store(0, Ordering::Release);
        for reader in &SHARED.readers {
            reader.store(0, Ordering::Relaxed);
        }
        for allocated in &ALLOCATED {
            allocated.store(0, Ordering::Relaxed);
        }
        ALLOCATED[self.index].store(1, Ordering::Release);
        SHARED
            .high_water
            .store(self.index as u32 + 1, Ordering::Release);
    }

    pub(in crate::runtime) fn shared(&self) -> &AtomicSync {
        &SHARED
    }

    pub(in crate::runtime) fn reader(&self) -> &AtomicU32 {
        &SHARED.readers[self.index]
    }

    pub(in crate::runtime) fn owner(&self) -> u64 {
        self.index as u64 + 1
    }

    /// 每次原生返回以及注销都调用；只清理本线程持有的状态。
    pub(in crate::runtime) fn release(&self) {
        self.reader().store(0, Ordering::Release);
        let _ = SHARED.writer.compare_exchange(
            self.owner() as u32,
            0,
            Ordering::AcqRel,
            Ordering::Relaxed,
        );
    }
}

impl Drop for AtomicSlot {
    fn drop(&mut self) {
        self.release();
        ALLOCATED[self.index].store(0, Ordering::Release);
    }
}
