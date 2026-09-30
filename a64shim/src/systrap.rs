//! systrap 共享队列的 worker 侧。字段和状态值由上游头文件生成。

use core::{
    ffi::c_void,
    ptr::NonNull,
    sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
};

use crate::{
    cbinding::sysmsg as abi,
    error::Error,
    sys::raw_syscall,
};

const QUEUE_SIZE: u32 = abi::MAX_CONTEXT_QUEUE_ENTRIES;
const INVALID_CONTEXT: u64 = abi::INVALID_CONTEXT_ID as u64;
const INVALID_THREAD: u32 = abi::INVALID_THREAD_ID;
const CONTEXT_STRIDE: usize = abi::ALLOCATED_SIZEOF_THREAD_CONTEXT_STRUCT as usize;

const _: () = {
    assert!(core::mem::size_of::<abi::context_queue>() == 33152);
    assert!(core::mem::align_of::<abi::context_queue>() == 64);
    assert!(core::mem::size_of::<abi::thread_context>() <= CONTEXT_STRIDE);
};

/// 两个共享映射在本进程中的地址。地址可与 sentry 侧不同。
///
/// # Safety
/// 调用方须保持映射和 FD 在所有 worker 线程退出前有效；queue 至少
/// 33152 字节，contexts 至少 4096 * 4096 字节，且按页对齐。
pub struct QueueView {
    queue: NonNull<abi::context_queue>,
    contexts: NonNull<u8>,
}

// SAFETY: all shared mutable words accessed here are atomic. Context payload
// ownership is transferred via the queue's atomic claim operation.
unsafe impl Send for QueueView {}
unsafe impl Sync for QueueView {}

#[derive(Clone, Copy)]
pub struct ContextSlot {
    ptr: NonNull<abi::thread_context>,
    pub id: u32,
}

impl ContextSlot {
    pub fn as_ptr(&self) -> *mut abi::thread_context {
        self.ptr.as_ptr()
    }
}

impl QueueView {
    /// # Safety
    /// `queue` and `contexts` satisfy the mapping and alignment contract above.
    pub unsafe fn new(queue: *mut c_void, contexts: *mut c_void) -> Option<Self> {
        if (queue as usize) & 63 != 0 || (contexts as usize) & (CONTEXT_STRIDE - 1) != 0 {
            return None;
        }
        Some(Self {
            queue: NonNull::new(queue.cast())?,
            contexts: NonNull::new(contexts.cast())?,
        })
    }

    #[inline]
    fn word(&self, field: *mut u32) -> &AtomicU32 {
        // SAFETY: gVisor aligns every queue control word to at least 4 bytes.
        unsafe { AtomicU32::from_ptr(field) }
    }

    fn active_threads(&self) -> &AtomicU32 {
        self.word(unsafe { core::ptr::addr_of_mut!((*self.queue.as_ptr()).num_active_threads) })
    }

    fn spinning_threads(&self) -> &AtomicU32 {
        self.word(unsafe { core::ptr::addr_of_mut!((*self.queue.as_ptr()).num_spinning_threads) })
    }

    fn wakeups(&self) -> &AtomicU32 {
        self.word(unsafe { core::ptr::addr_of_mut!((*self.queue.as_ptr()).num_threads_to_wakeup) })
    }

    fn active_contexts(&self) -> &AtomicU32 {
        self.word(unsafe { core::ptr::addr_of_mut!((*self.queue.as_ptr()).num_active_contexts) })
    }

    /// 置 stop 后唤醒全部等待线程（置位者补 FUTEX_WAKE 的约定;
    /// 128 次唤醒覆盖线程上限,detach 低频不计成本）。
    pub(crate) fn wake_all(&self) {
        let wakeups = self.wakeups();
        wakeups.fetch_add(1, Ordering::AcqRel);
        for _ in 0..128 {
            let _ = futex_wake(wakeups.as_ptr());
        }
    }

    /// 每个 bionic worker 线程出生后调用一次，对齐上游 init_new_thread。
    pub fn register_thread(&self) {
        self.active_threads().fetch_add(1, Ordering::AcqRel);
        let wakeups = self.wakeups();
        loop {
            let pending = wakeups.load(Ordering::Acquire);
            if pending == 0
                || wakeups
                    .compare_exchange(pending, pending - 1, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            {
                return;
            }
        }
    }


    fn try_take(&self, thread_id: u32) -> Result<Option<ContextSlot>, Error> {
        let start = self.word(unsafe { core::ptr::addr_of_mut!((*self.queue.as_ptr()).start) });
        let end = self.word(unsafe { core::ptr::addr_of_mut!((*self.queue.as_ptr()).end) });
        while start.load(Ordering::Acquire) != end.load(Ordering::Acquire) {
            let idx = start.load(Ordering::Acquire);
            let ring = unsafe { core::ptr::addr_of_mut!((*self.queue.as_ptr()).ringbuffer) };
            let slot = unsafe { ring.cast::<u64>().add((idx % QUEUE_SIZE) as usize) };
            let entry = unsafe { AtomicU64::from_ptr(slot) };
            let value = entry.load(Ordering::Acquire);
            if (value >> 32) != u64::from(idx) {
                core::hint::spin_loop();
                continue;
            }
            if entry
                .compare_exchange(value, INVALID_CONTEXT, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                continue;
            }
            let id = value as u32;
            if id == abi::INVALID_CONTEXT_ID {
                continue;
            }
            start.fetch_add(1, Ordering::AcqRel);
            if id > abi::MAX_GUEST_CONTEXTS {
                return Err(Error::Queue("systrap context ID 越界"));
            }
            let ptr = unsafe {
                self.contexts
                    .as_ptr()
                    .add(id as usize * CONTEXT_STRIDE)
                    .cast::<abi::thread_context>()
            };
            let ctx = NonNull::new(ptr).ok_or(Error::Queue("systrap context 指针为空"))?;
            unsafe { AtomicU32::from_ptr(core::ptr::addr_of_mut!((*ptr).thread_id)) }
                .store(thread_id, Ordering::Release);
            unsafe { AtomicU64::from_ptr(core::ptr::addr_of_mut!((*ptr).acked_time)) }
                .store(cputicks(), Ordering::Release);
            return Ok(Some(ContextSlot { ptr: ctx, id }));
        }
        Ok(None)
    }

    /// 收一笔漏账的唤醒计数:sentry 的 kick(wakeups++)以"有线程因而醒来
    /// 取走上下文"为配对;若线程在旋转期直接取走(未经 futex 睡眠),kick 的
    /// 计数会永久泄漏,泄漏后 canKick 的(active+toWakeup+1>activeContexts)
    /// 判定永假 → 全体睡眠后的下一次发布再也唤不醒人(死锁,P0 根因)。
    /// 固定线程池没有上游"踢不动就新建 stub 线程"的兜底(新生会吸走计数),
    /// 故取走成功时顺带收账。
    fn drain_wakeup_if_pending(&self) {
        let wakeups = self.wakeups();
        let pending = wakeups.load(Ordering::Acquire);
        if pending != 0 {
            let _ = wakeups.compare_exchange(
                pending,
                pending - 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
    }

    /// 等待 systrap 原版 sentry 发布的下一个上下文。
    pub fn wait_next(
        &self,
        thread_id: u32,
        stop: &AtomicBool,
    ) -> Result<Option<ContextSlot>, Error> {
        // register_thread has already counted this thread as active. The count
        // remains active across complete() and the next call to wait_next().
        while !stop.load(Ordering::Acquire) {
            /* 短自旋窗:ping-pong 场景 sentry 处理 syscall 的 ~µs 级时延内
             * 线程保持旋转,省下 futex 睡眠/唤醒的调度往返(约百 µs 级,
             * 是 getpid 206µs 的主要构成)。上限后仍睡,空闲不烧 CPU。 */
            let spin_deadline = cputicks() + spin_ticks();
            self.spinning_threads().fetch_add(1, Ordering::AcqRel);
            loop {
                match self.try_take(thread_id) {
                    Ok(Some(ctx)) => {
                        self.spinning_threads().fetch_sub(1, Ordering::AcqRel);
                        self.drain_wakeup_if_pending();
                        return Ok(Some(ctx));
                    }
                    Ok(None) => {}
                    Err(err) => {
                        self.spinning_threads().fetch_sub(1, Ordering::AcqRel);
                        self.active_threads().fetch_sub(1, Ordering::AcqRel);
                        return Err(err);
                    }
                }
                if cputicks() >= spin_deadline || stop.load(Ordering::Acquire) {
                    break;
                }
                core::hint::spin_loop();
            }
            self.spinning_threads().fetch_sub(1, Ordering::AcqRel);
            // 保留原有的失活复查/睡眠路径(对齐上游:睡眠前复查一次)。
            self.active_threads().fetch_sub(1, Ordering::AcqRel);
            // Recheck after becoming inactive. This closes the race with a
            // sentry add that observed an active worker and did not kick us.
            match self.try_take(thread_id) {
                Ok(Some(ctx)) => {
                    self.active_threads().fetch_add(1, Ordering::AcqRel);
                    self.drain_wakeup_if_pending();
                    return Ok(Some(ctx));
                }
                Ok(None) => {}
                Err(err) => return Err(err),
            }
            let wakeups = self.wakeups();
            loop {
                let pending = wakeups.load(Ordering::Acquire);
                if pending != 0
                    && wakeups
                        .compare_exchange(pending, pending - 1, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                {
                    break;
                }
                if stop.load(Ordering::Acquire) {
                    break;
                }
                /* 50ms 有界等待(非上游的无限期):固定线程池没有上游
                 * "踢不动就新生 stub"的兜底,一旦令牌/唤醒在竞争中丢失
                 * (实测:token=1 挂起且有 expected=0 停泊者,socket_stress
                 * 楔住形态),无限等=永久楔住。有界轮询让该族缺陷上限
                 * 50ms 自愈;空闲时代价=每线程 20 次/秒的 try_take。 */
                let ts = libc::timespec {
                    tv_sec: 0,
                    tv_nsec: 50_000_000,
                };
                let _ = futex_wait_timeout(wakeups.as_ptr(), 0, &ts);
            }
            self.active_threads().fetch_add(1, Ordering::AcqRel);
        }
        self.active_threads().fetch_sub(1, Ordering::AcqRel);
        Ok(None)
    }

    /// 把 syscall/fault 现场交回 sentry，字段发布次序对齐上游。
    pub fn complete(
        &self,
        slot: &ContextSlot,
        thread_id: u32,
        state: u32,
    ) -> Result<(), Error> {
        if state != abi::context_state_CONTEXT_STATE_SYSCALL
            && state != abi::context_state_CONTEXT_STATE_SYSCALL_TRAP
            && state != abi::context_state_CONTEXT_STATE_FAULT
        {
            return Err(Error::Queue("不支持的 systrap 上行状态"));
        }
        let ptr = slot.ptr.as_ptr();
        self.active_contexts().fetch_sub(1, Ordering::AcqRel);
        unsafe { AtomicU32::from_ptr(core::ptr::addr_of_mut!((*ptr).last_thread_id)) }
            .store(thread_id, Ordering::Release);
        unsafe { AtomicU64::from_ptr(core::ptr::addr_of_mut!((*ptr).state_changed_time)) }
            .store(cputicks(), Ordering::Release);
        let state_word = unsafe { AtomicU32::from_ptr(core::ptr::addr_of_mut!((*ptr).state)) };
        state_word.store(state, Ordering::Release);
        unsafe { AtomicU32::from_ptr(core::ptr::addr_of_mut!((*ptr).thread_id)) }
            .store(INVALID_THREAD, Ordering::Release);
        let fast = unsafe { AtomicU32::from_ptr(core::ptr::addr_of_mut!((*ptr).sentry_fast_path)) };
        if fast.load(Ordering::Acquire) == 0 {
            let _ = futex_wake(state_word.as_ptr());
        }
        Ok(())
    }
}

#[inline]
fn cputicks() -> u64 {
    crate::arch::cntvct()
}

/// 自旋窗时长:100µs(以 cntfrq 折算);OnceLock 只读一次寄存器。
fn spin_ticks() -> u64 {
    static TICKS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *TICKS.get_or_init(|| crate::arch::cntfrq() / 10_000)
}

pub(crate) fn futex_wait(addr: *mut u32, expected: u32) -> i64 {
    // 对齐上游 stub 的无限期等待：唤醒只依赖对方先写共享字再 FUTEX_WAKE，
    // 两侧在入睡前都会重查共享字，不会错过唤醒。空闲执行线程不应周期性
    // 轮询；将来若要置 stop，必须在置位后对同一 futex 字 FUTEX_WAKE。
    raw_syscall(
        libc::SYS_futex as u64,
        [addr as u64, libc::FUTEX_WAIT as u64, expected as u64, 0, 0, 0],
    )
}

/// 带超时的 futex 等待(相对时限);仅用于令牌循环的有界轮询。
pub(crate) fn futex_wait_timeout(addr: *mut u32, expected: u32, ts: &libc::timespec) -> i64 {
    raw_syscall(
        libc::SYS_futex as u64,
        [
            addr as u64,
            libc::FUTEX_WAIT as u64,
            expected as u64,
            ts as *const _ as u64,
            0,
            0,
        ],
    )
}

pub(crate) fn futex_wake(addr: *mut u32) -> i64 {
    raw_syscall(
        libc::SYS_futex as u64,
        [addr as u64, libc::FUTEX_WAKE as u64, 1, 0, 0, 0],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        alloc::{Layout, alloc_zeroed, dealloc},
        sync::Arc,
        thread,
        time::Duration,
    };

    #[test]
    fn shared_queue_handoff() {
        let queue_layout =
            Layout::from_size_align(core::mem::size_of::<abi::context_queue>(), 64).unwrap();
        let context_layout =
            Layout::from_size_align(CONTEXT_STRIDE * QUEUE_SIZE as usize, CONTEXT_STRIDE).unwrap();
        let queue = unsafe { alloc_zeroed(queue_layout) };
        let contexts = unsafe { alloc_zeroed(context_layout) };
        assert!(!queue.is_null() && !contexts.is_null());
        let view = Arc::new(unsafe { QueueView::new(queue.cast(), contexts.cast()).unwrap() });
        let stop = Arc::new(AtomicBool::new(false));
        let worker = {
            let view = Arc::clone(&view);
            let stop = Arc::clone(&stop);
            thread::spawn(move || {
                view.register_thread();
                let slot = view.wait_next(17, &stop).unwrap().unwrap();
                assert_eq!(slot.id, 7);
                view.complete(&slot, 17, abi::context_state_CONTEXT_STATE_SYSCALL_TRAP)
                    .unwrap();
                view.unregister_thread();
            })
        };
        thread::sleep(Duration::from_millis(10));
        let q = queue.cast::<abi::context_queue>();
        let ring = unsafe { core::ptr::addr_of_mut!((*q).ringbuffer).cast::<u64>() };
        unsafe { AtomicU64::from_ptr(ring) }.store(7, Ordering::Release);
        view.active_contexts().store(1, Ordering::Release);
        view.word(unsafe { core::ptr::addr_of_mut!((*q).end) })
            .store(1, Ordering::Release);
        view.wakeups().fetch_add(1, Ordering::AcqRel);
        let _ = futex_wake(view.wakeups().as_ptr());
        worker.join().unwrap();
        let ctx = unsafe {
            contexts
                .add(7 * CONTEXT_STRIDE)
                .cast::<abi::thread_context>()
        };
        assert_eq!(
            unsafe { AtomicU32::from_ptr(core::ptr::addr_of_mut!((*ctx).state)) }
                .load(Ordering::Acquire),
            abi::context_state_CONTEXT_STATE_SYSCALL_TRAP
        );
        assert_eq!(view.active_contexts().load(Ordering::Acquire), 0);
        assert_eq!(view.active_threads().load(Ordering::Acquire), 0);
        drop(view);
        unsafe {
            dealloc(queue, queue_layout);
            dealloc(contexts, context_layout)
        };
    }
}
