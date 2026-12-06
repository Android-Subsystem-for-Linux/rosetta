mod layout;
mod payload;
mod producer;

use super::*;

/// 只供测试的 Sentry 侧原始视图；没有手写共享镜像 struct。
#[derive(Clone, Copy)]
pub(super) struct Peer {
    base: u64,
}

impl Peer {
    pub fn at(base: u64) -> Self {
        Self { base }
    }

    pub fn word(&self, offset: usize) -> &AtomicU32 {
        assert!(offset + size_of::<u32>() <= CONTEXT_QUEUE_SIZE);
        unsafe { &*((self.base as usize + offset) as *const _) }
    }

    pub fn slot(&self, index: u32) -> &AtomicU64 {
        let offset = CONTEXT_QUEUE_RINGBUFFER_OFFSET
            + (index % COUNT) as usize * CONTEXT_QUEUE_RINGBUFFER_ELEMENT_SIZE;
        unsafe { &*((self.base as usize + offset) as *const _) }
    }

    pub fn tc_word(&self, id: u32, offset: usize) -> &AtomicU32 {
        unsafe { &*(self.context(id, offset).cast()) }
    }

    pub fn tc_wide(&self, id: u32, offset: usize) -> &AtomicU64 {
        unsafe { &*(self.context(id, offset).cast()) }
    }

    pub fn msg_word(&self, id: u32, offset: usize) -> &AtomicU32 {
        unsafe { &*((self.base + MSG_OFFSET + u64::from(id) * PAGE + offset as u64) as *const _) }
    }

    pub fn msg_bytes(&self, address: u64) -> [u8; MSG_SIZE] {
        unsafe { ((self.base + address - STUB) as *const [u8; MSG_SIZE]).read_volatile() }
    }

    pub fn read<T: Copy>(&self, id: u32, offset: usize) -> T {
        unsafe { self.context(id, offset).cast::<T>().read_volatile() }
    }

    pub fn write<T: Copy>(&self, id: u32, offset: usize, value: T) {
        unsafe { self.context(id, offset).cast::<T>().write_volatile(value) };
    }

    fn context(&self, id: u32, offset: usize) -> *mut u8 {
        assert!(id < COUNT && offset < STRIDE as usize);
        (self.base + Q_BYTES + u64::from(id) * STRIDE + offset as u64) as *mut u8
    }
}
