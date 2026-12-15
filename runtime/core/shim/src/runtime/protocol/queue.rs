//! 缓存行隔离的无锁票号 `DispatchQueue` 消费端与兼容 ARMv8.3 `+rcpc` 的休眠唤醒协议。

use super::{cpu_yield, ticks};
use crate::runtime::{
    RunControl, abi::*, files::FileResource, futex, memory::AddressSpace, shared,
};
use std::{
    io, mem,
    ptr::NonNull,
    sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
};

const SLOTS: u32 = MAX_CONTEXT_SLOTS;
const STRIDE: usize = CONTEXT_SLOT_STRIDE as usize;
const QUEUE_SPIN_BATCH: u32 = 64;

const _: () = {
    assert!(CONTEXT_SLOT_SIZE == STRIDE);
    assert!(DISPATCH_QUEUE_RING_ARRAY_LEN == SLOTS as usize);
    assert!(DISPATCH_QUEUE_RING_ELEMENT_SIZE == mem::size_of::<AtomicU64>());
    assert!(SLOTS.is_power_of_two());
    assert!(MAX_CONTEXTS + 1 == SLOTS);
};

pub struct DispatchQueue {
    queue: NonNull<u8>,
    slots: NonNull<u8>,
    deep_sleep: u64,
    /// 进程内至多允许 1 条空闲执行线程在队列上自旋等待唤醒，其余空闲线程直接进入 futex 休眠。
    queue_spinner: AtomicBool,
}

// SAFETY: 协议原子字跨线程安全共享；各 ContextSlot 载荷由门铃状态机独占保护。
unsafe impl Send for DispatchQueue {}
unsafe impl Sync for DispatchQueue {}

struct SleepGuard<'a>(&'a AtomicU32);

impl Drop for SleepGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

impl DispatchQueue {
    pub(super) fn from_raw(queue: NonNull<u8>, slots: NonNull<u8>, deep_sleep: u64) -> Self {
        Self {
            queue,
            slots,
            deep_sleep,
            queue_spinner: AtomicBool::new(false),
        }
    }

    /// 校验已映射的独立 `DispatchQueue` 与 `ContextSlot[4096]` 区域并固定协议页；
    /// 供独立 `queue_peer` 与单测使用。
    ///
    /// # Safety
    /// 调用方保证队列/槽区由 `memory` 连续共享 RW 映射，并在本对象与全部线程退出前稳定有效。
    pub unsafe fn new(
        space: &mut AddressSpace,
        queue_address: u64,
        slots_address: u64,
        memory: &FileResource,
        deep_sleep: u64,
    ) -> io::Result<Self> {
        let invalid = || io::Error::from_raw_os_error(libc::EINVAL);
        if !queue_address.is_multiple_of(CACHE_LINE_SIZE)
            || !slots_address.is_multiple_of(CONTEXT_SLOT_STRIDE)
        {
            return Err(invalid());
        }
        let queue_end = queue_address
            .checked_add(DISPATCH_QUEUE_BYTES)
            .ok_or_else(invalid)?;
        let slots_end = slots_address
            .checked_add(CONTEXT_SLOTS_BYTES)
            .ok_or_else(invalid)?;
        if queue_address < slots_end && slots_address < queue_end {
            return Err(invalid());
        }
        let prot = libc::PROT_READ | libc::PROT_WRITE;
        let queue = shared::mapping(space, queue_address..queue_end, memory, None, prot)?;
        let slots = shared::mapping(space, slots_address..slots_end, memory, None, prot)?;
        let (_, queue_src) = shared::source_range(space, queue_address..queue_end)?;
        let (_, slots_src) = shared::source_range(space, slots_address..slots_end)?;
        if queue_src.start < slots_src.end && slots_src.start < queue_src.end {
            return Err(invalid());
        }
        space.pin_protocol(&[
            shared::pages(queue_address..queue_end)?,
            shared::pages(slots_address..slots_end)?,
        ])?;
        Ok(Self {
            queue,
            slots,
            deep_sleep,
            queue_spinner: AtomicBool::new(false),
        })
    }

    pub(super) fn deep_sleep(&self) -> u64 {
        self.deep_sleep
    }

    pub(super) fn word(&self, offset: usize) -> &AtomicU32 {
        // SAFETY: offset 来自 wire 生成的已对齐字段偏移，队列页在对象存续期间固定。
        unsafe { &*self.queue.as_ptr().add(offset).cast() }
    }

    fn ring_entry(&self, slot: usize) -> &AtomicU64 {
        debug_assert!(slot < SLOTS as usize);
        // SAFETY: ring 数组长度为 SLOTS 且按 8 字节对齐。
        unsafe {
            &*self
                .queue
                .as_ptr()
                .add(DISPATCH_QUEUE_RING_OFFSET)
                .cast::<AtomicU64>()
                .add(slot)
        }
    }

    pub(super) fn slot_ptr(&self, cid: u32) -> *mut u8 {
        debug_assert!(cid < MAX_CONTEXTS);
        // SAFETY: slots 覆盖全部 MAX_CONTEXT_SLOTS * STRIDE 字节。
        unsafe { self.slots.as_ptr().add(cid as usize * STRIDE) }
    }

    pub(super) fn fast_path_disabled(&self) -> bool {
        self.word(DISPATCH_QUEUE_FAST_PATH_DISABLED_OFFSET)
            .load(Ordering::Acquire)
            != 0
    }

    pub(super) fn is_empty(&self) -> bool {
        self.word(DISPATCH_QUEUE_HEAD_OFFSET)
            .load(Ordering::Acquire)
            == self
                .word(DISPATCH_QUEUE_TAIL_OFFSET)
                .load(Ordering::Acquire)
    }

    /// 休眠前以 `Ordering::SeqCst` 重读 `Tail`（强制 ARM64 `LDAR`），防止 ARMv8.3 `+rcpc`
    /// 将 `Acquire` 降为 `LDAPR` 绕过前序 `sleeping_threads.fetch_add(1, SeqCst)` 造成丢唤醒。
    fn is_empty_seqcst(&self) -> bool {
        self.word(DISPATCH_QUEUE_HEAD_OFFSET)
            .load(Ordering::Acquire)
            == self.word(DISPATCH_QUEUE_TAIL_OFFSET).load(Ordering::SeqCst)
    }

    fn sleeping_threads(&self) -> &AtomicU32 {
        self.word(DISPATCH_QUEUE_SLEEPING_THREADS_OFFSET)
    }

    fn wake_seq(&self) -> &AtomicU32 {
        self.word(DISPATCH_QUEUE_WAKE_SEQ_OFFSET)
    }

    /// 无锁认领队头 CID，验证票号与 `Doorbell == RUN_QUEUED`（掩码掉 `WaitBit`）。
    pub(super) fn take_id(&self, control: &RunControl) -> io::Result<Option<u32>> {
        let head_word = self.word(DISPATCH_QUEUE_HEAD_OFFSET);
        let tail_word = self.word(DISPATCH_QUEUE_TAIL_OFFSET);
        let index = loop {
            let head = head_word.load(Ordering::Acquire);
            let tail = tail_word.load(Ordering::Acquire);
            if head == tail {
                return Ok(None);
            }
            if tail.wrapping_sub(head) > MAX_CONTEXTS {
                // 若在读 head 与 tail 之间被抢占导致二者共同推进，重读 head 区分抢占与真损坏。
                if head_word.load(Ordering::Acquire) != head {
                    continue;
                }
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("corrupted dispatch queue counters: head={head} tail={tail}"),
                ));
            }
            let next = head.wrapping_add(1);
            if head_word
                .compare_exchange_weak(head, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                break head;
            }
            cpu_yield();
        };

        let entry_word = self.ring_entry((index % SLOTS) as usize);
        let cid = loop {
            let entry = entry_word.load(Ordering::Acquire);
            let ticket = (entry >> RING_INDEX_SHIFT) as u32;
            let id = entry as u32;
            if ticket == index && id != INVALID_CONTEXT_ID {
                // 释放本环槽给下一圈生产者（index + SLOTS），杜绝慢生产者/慢消费者覆盖。
                let next_ticket = index.wrapping_add(SLOTS);
                let empty =
                    (u64::from(next_ticket) << RING_INDEX_SHIFT) | u64::from(INVALID_CONTEXT_ID);
                entry_word.store(empty, Ordering::Release);
                break id;
            }
            if control.is_stopping() {
                return Ok(None);
            }
            cpu_yield();
        };

        if cid >= MAX_CONTEXTS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("dispatch queue returned out-of-range cid={cid}"),
            ));
        }

        let slot = self.slot_ptr(cid);
        // SAFETY: cid < MAX_CONTEXTS 且 DOORBELL 偏移已对齐。
        let doorbell = unsafe { &*slot.add(CONTEXT_SLOT_DOORBELL_OFFSET).cast::<AtomicU32>() };
        let state = doorbell.load(Ordering::Acquire) & DOORBELL_STATE_MASK;
        if state == DOORBELL_UNEXPECTED_DEATH {
            return Ok(None);
        }
        if state != DOORBELL_RUN_QUEUED {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("dispatch queue cid={cid} has unexpected doorbell state={state}"),
            ));
        }
        Ok(Some(cid))
    }

    /// 进程内单自旋者：脱绑或空队后由至多 1 条线程短自旋承接跨线程唤醒（避免内核 futex）。
    fn spin_take_id(&self, control: &RunControl) -> io::Result<Option<u32>> {
        if self.deep_sleep == 0 || self.fast_path_disabled() {
            return Ok(None);
        }
        if self
            .queue_spinner
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return Ok(None);
        }
        struct SpinnerGuard<'a>(&'a AtomicBool);
        impl Drop for SpinnerGuard<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let _guard = SpinnerGuard(&self.queue_spinner);
        let mut iter = 0u32;
        let mut spin_start: Option<u64> = None;
        loop {
            if let Some(cid) = self.take_id(control)? {
                return Ok(Some(cid));
            }
            if control.is_stopping() || self.fast_path_disabled() {
                return Ok(None);
            }
            if (iter & (QUEUE_SPIN_BATCH - 1)) == QUEUE_SPIN_BATCH - 1 {
                let now = ticks();
                let start = *spin_start.get_or_insert(now);
                if now.wrapping_sub(start) >= self.deep_sleep {
                    return Ok(None);
                }
            }
            iter = iter.wrapping_add(1);
            cpu_yield();
        }
    }

    /// 阻塞等待直到认领一个 CID 或收到 `control.is_stopping()`。
    pub(super) fn sleep(&self, control: &RunControl) -> io::Result<Option<u32>> {
        loop {
            if control.is_stopping() {
                return Ok(None);
            }
            if let Some(cid) = self.take_id(control)? {
                return Ok(Some(cid));
            }
            if let Some(cid) = self.spin_take_id(control)? {
                return Ok(Some(cid));
            }
            if control.is_stopping() {
                return Ok(None);
            }
            let seq = self.wake_seq().load(Ordering::Acquire);
            self.sleeping_threads().fetch_add(1, Ordering::SeqCst);
            let _guard = SleepGuard(self.sleeping_threads());
            if control.is_stopping() {
                return Ok(None);
            }
            if !self.is_empty_seqcst() {
                continue;
            }
            futex::wait(self.wake_seq(), seq, futex::Scope::Shared)?;
        }
    }

    /// 唤醒全部睡在 `WakeSeq` 上的本地执行线程以加速关停退出。
    pub fn wake_for_shutdown(&self) -> io::Result<()> {
        self.wake_seq().fetch_add(1, Ordering::Release);
        futex::wake(self.wake_seq(), i32::MAX as u32, futex::Scope::Shared)?;
        Ok(())
    }
}
