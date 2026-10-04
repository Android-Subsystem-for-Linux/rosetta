//! 上游 sysmsg 的共享内存视图。payload 仅在队列转移所有权后读取或写入;
//! 控制字段逐字原子访问,不向 Rust 暴露跨进程 &mut 引用。
#![allow(unsafe_code)]

use super::{ContextId, GuestImage, HostAddress};
use crate::{cbinding::sysmsg as raw, runtime::sys};
use core::{
    ptr::NonNull,
    sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering},
};
use rustix::{
    fd::AsFd,
    mm::{self, MapFlags, ProtFlags},
};
use std::sync::Arc;

pub use raw::{
    context_state_CONTEXT_STATE_FAULT as FAULT, context_state_CONTEXT_STATE_NONE as NONE,
    context_state_CONTEXT_STATE_SYSCALL_TRAP as SYSCALL,
};
pub const INVALID_THREAD: u32 = raw::INVALID_THREAD_ID;
pub const CONTEXT_STRIDE: usize = raw::ALLOCATED_SIZEOF_THREAD_CONTEXT_STRUCT as usize;
pub const CONTEXTS: usize = raw::MAX_CONTEXT_QUEUE_ENTRIES as usize;
pub const QUEUE_BYTES: usize = core::mem::size_of::<raw::context_queue>();
pub const CONTEXT_BYTES: usize = CONTEXT_STRIDE * CONTEXTS;
pub const PTREGS: u32 = core::mem::offset_of!(raw::thread_context, ptregs) as u32;
pub const TLS: u32 = core::mem::offset_of!(raw::thread_context, tls) as u32;
pub const FP_CHANGED: u32 = core::mem::offset_of!(raw::thread_context, fpstate_changed) as u32;
pub const SIGNO: u32 = core::mem::offset_of!(raw::thread_context, signo) as u32;
pub const SIGINFO: u32 = core::mem::offset_of!(raw::thread_context, siginfo) as u32;
pub const ERROR: u32 = core::mem::offset_of!(raw::thread_context, err) as u32;

/// mmap 生命周期的唯一所有者。创建后只交给共享视图或 syscall 服务。
pub struct Region {
    address: NonNull<u8>,
    length: usize,
    parent: Option<Arc<Region>>,
}
unsafe impl Send for Region {}
unsafe impl Sync for Region {}

impl Region {
    pub fn map_file(
        fd: impl AsFd,
        offset: u64,
        length: usize,
        write: bool,
    ) -> rustix::io::Result<Arc<Self>> {
        let protection = if write {
            ProtFlags::READ | ProtFlags::WRITE
        } else {
            ProtFlags::READ
        };
        let address = unsafe {
            mm::mmap(
                core::ptr::null_mut(),
                length,
                protection,
                MapFlags::SHARED,
                fd,
                offset,
            )?
        };
        Ok(Arc::new(Self {
            address: NonNull::new(address.cast()).expect("mmap 非空"),
            length,
            parent: None,
        }))
    }
    pub fn anonymous(length: usize) -> rustix::io::Result<Arc<Self>> {
        let address = unsafe {
            mm::mmap_anonymous(
                core::ptr::null_mut(),
                length,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::PRIVATE,
            )?
        };
        Ok(Arc::new(Self {
            address: NonNull::new(address.cast()).expect("mmap 非空"),
            length,
            parent: None,
        }))
    }
    pub fn view(
        parent: Arc<Self>,
        offset: usize,
        length: usize,
    ) -> Result<Arc<Self>, &'static str> {
        if length == 0
            || offset
                .checked_add(length)
                .is_none_or(|end| end > parent.length)
        {
            return Err("共享视图超出父映射");
        }
        let address = unsafe { NonNull::new_unchecked(parent.address.as_ptr().add(offset)) };
        Ok(Arc::new(Self {
            address,
            length,
            parent: Some(parent),
        }))
    }
    pub fn address(&self) -> HostAddress {
        HostAddress(self.address.as_ptr() as u64)
    }
    pub fn length(&self) -> usize {
        self.length
    }
    fn ptr<T>(&self, offset: usize) -> *mut T {
        assert!(
            offset + core::mem::size_of::<T>() <= self.length,
            "共享视图布局超出映射"
        );
        unsafe { self.address.as_ptr().add(offset).cast() }
    }
}

impl Drop for Region {
    fn drop(&mut self) {
        if self.parent.is_none() {
            let _ = unsafe { mm::munmap(self.address.as_ptr().cast(), self.length) };
        }
    }
}

#[repr(C)]
struct Spinning {
    length: u32,
    start: u32,
    end: u32,
    start_times: [u64; 256],
    reenqueue: [u8; 256],
}

const _: () = {
    assert!(QUEUE_BYTES == 33152);
    assert!(core::mem::align_of::<raw::context_queue>() == 64);
    assert!(PTREGS == 3592);
    assert!(core::mem::size_of::<raw::thread_context>() <= 4096);
    assert!(core::mem::size_of::<Spinning>() <= 4096);
    assert!(core::mem::offset_of!(Spinning, start_times) == 16);
};

pub struct Queue {
    queue: Arc<Region>,
    contexts: Arc<Region>,
    spinning: Arc<Region>,
    deep_sleep: u64,
}

impl Queue {
    pub fn new(
        queue: Arc<Region>,
        contexts: Arc<Region>,
        spinning: Arc<Region>,
        deep_sleep: u64,
    ) -> Result<Arc<Self>, &'static str> {
        if queue.length() < QUEUE_BYTES
            || contexts.length() < CONTEXT_BYTES
            || spinning.length() < 4096
            || deep_sleep == 0
        {
            return Err("sysmsg 映射或时基不完整");
        }
        Ok(Arc::new(Self {
            queue,
            contexts,
            spinning,
            deep_sleep,
        }))
    }
    fn q(&self) -> *mut raw::context_queue {
        self.queue.ptr(0)
    }
    fn spin(&self) -> *mut Spinning {
        self.spinning.ptr(0)
    }
    fn word(&self, field: *mut u32) -> &AtomicU32 {
        unsafe { AtomicU32::from_ptr(field) }
    }
    fn wide(&self, field: *mut u64) -> &AtomicU64 {
        unsafe { AtomicU64::from_ptr(field) }
    }
    fn active_threads(&self) -> &AtomicU32 {
        self.word(unsafe { core::ptr::addr_of_mut!((*self.q()).num_active_threads) })
    }
    fn spinning_threads(&self) -> &AtomicU32 {
        self.word(unsafe { core::ptr::addr_of_mut!((*self.q()).num_spinning_threads) })
    }
    fn active_contexts(&self) -> &AtomicU32 {
        self.word(unsafe { core::ptr::addr_of_mut!((*self.q()).num_active_contexts) })
    }
    fn wakeups(&self) -> &AtomicU32 {
        self.word(unsafe { core::ptr::addr_of_mut!((*self.q()).num_threads_to_wakeup) })
    }
    fn fast_disabled(&self) -> bool {
        self.word(unsafe { core::ptr::addr_of_mut!((*self.q()).fast_path_disabled) })
            .load(Ordering::Acquire)
            != 0
    }
    fn spinning_len(&self) -> &AtomicU32 {
        self.word(unsafe { core::ptr::addr_of_mut!((*self.spin()).length) })
    }
    fn spinning_start(&self) -> &AtomicU32 {
        self.word(unsafe { core::ptr::addr_of_mut!((*self.spin()).start) })
    }
    fn spinning_end(&self) -> &AtomicU32 {
        self.word(unsafe { core::ptr::addr_of_mut!((*self.spin()).end) })
    }
    fn spinning_time(&self, index: u32) -> &AtomicU64 {
        self.wide(unsafe {
            core::ptr::addr_of_mut!((*self.spin()).start_times)
                .cast::<u64>()
                .add((index % 256) as usize)
        })
    }
    fn spinning_reenqueue(&self, index: u32) -> &AtomicU8 {
        unsafe {
            AtomicU8::from_ptr(
                core::ptr::addr_of_mut!((*self.spin()).reenqueue)
                    .cast::<u8>()
                    .add((index % 256) as usize),
            )
        }
    }

    fn decrement_wakeup(&self) -> bool {
        let wakeups = self.wakeups();
        let mut value = wakeups.load(Ordering::Acquire);
        while value != 0 {
            match wakeups.compare_exchange_weak(
                value,
                value - 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(actual) => value = actual,
            }
        }
        false
    }
    pub fn register_thread(&self) {
        self.active_threads().fetch_add(1, Ordering::AcqRel);
        self.decrement_wakeup();
    }
    pub fn stop_waiters(&self) {
        let _ = sys::futex_wake(HostAddress(self.wakeups().as_ptr() as u64), i32::MAX as u32);
    }

    fn take(self: &Arc<Self>, thread: &ThreadMessage) -> Option<Context> {
        let q = self.q();
        let start = self.word(unsafe { core::ptr::addr_of_mut!((*q).start) });
        let end = self.word(unsafe { core::ptr::addr_of_mut!((*q).end) });
        while start.load(Ordering::Acquire) != end.load(Ordering::Acquire) {
            let index = start.load(Ordering::Acquire);
            let item = self.wide(unsafe {
                core::ptr::addr_of_mut!((*q).ringbuffer)
                    .cast::<u64>()
                    .add((index % CONTEXTS as u32) as usize)
            });
            let value = item.load(Ordering::Acquire);
            if value >> 32 != u64::from(index) {
                core::hint::spin_loop();
                continue;
            }
            if item
                .compare_exchange(
                    value,
                    u64::from(raw::INVALID_CONTEXT_ID),
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_err()
            {
                continue;
            }
            let id = value as u32;
            if id == raw::INVALID_CONTEXT_ID {
                continue;
            }
            start.fetch_add(1, Ordering::AcqRel);
            assert!(id <= raw::MAX_GUEST_CONTEXTS, "上游 context ID 不合法");
            let context = Context {
                owner: Arc::clone(self),
                id: ContextId(id),
            };
            thread.context(ContextId(id));
            context
                .word(unsafe { core::ptr::addr_of_mut!((*context.ptr()).thread_id) })
                .store(thread.id, Ordering::Release);
            context
                .wide(unsafe { core::ptr::addr_of_mut!((*context.ptr()).acked_time) })
                .store(sys::ticks(), Ordering::Release);
            return Some(context);
        }
        None
    }

    fn spin_push(&self, reenqueue: u8) -> bool {
        if reenqueue >= 2 {
            return false;
        }
        let length = self.spinning_len().fetch_add(1, Ordering::AcqRel) + 1;
        if length > 256 {
            self.spinning_len().fetch_sub(1, Ordering::AcqRel);
            return false;
        }
        let index = self.spinning_end().fetch_add(1, Ordering::AcqRel);
        self.spinning_reenqueue(index)
            .store(reenqueue, Ordering::Release);
        self.spinning_time(index)
            .store(sys::ticks(), Ordering::Release);
        true
    }
    fn spin_pop(&self) {
        self.spinning_end().fetch_sub(1, Ordering::AcqRel);
        self.spinning_len().fetch_sub(1, Ordering::AcqRel);
    }
    fn spin_remove_first(&self, timeout: u64) -> bool {
        let reenqueued;
        loop {
            let index = self.spinning_start().load(Ordering::Acquire);
            let time = self.spinning_time(index);
            let tick = time.load(Ordering::Acquire);
            if tick == 0 {
                core::hint::spin_loop();
                continue;
            }
            if sys::ticks().wrapping_sub(tick) < timeout {
                return false;
            }
            if self.spinning_start().load(Ordering::Acquire) != index {
                continue;
            }
            let count = self.spinning_reenqueue(index).load(Ordering::Acquire);
            if time
                .compare_exchange(tick, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                self.spinning_start().fetch_add(1, Ordering::AcqRel);
                reenqueued = count;
                break;
            }
        }
        self.spinning_len().fetch_sub(1, Ordering::AcqRel);
        timeout == 0 || !self.spin_push(reenqueued + 1)
    }
    fn fast(
        self: &Arc<Self>,
        thread: &ThreadMessage,
        deactivated: &mut Option<u32>,
        stop: &AtomicBool,
    ) -> Option<Context> {
        if !self.spin_push(0) {
            return None;
        }
        self.word(unsafe { core::ptr::addr_of_mut!((*self.q()).used_fast_path) })
            .store(1, Ordering::Release);
        loop {
            if let Some(context) = self.take(thread) {
                self.spin_pop();
                return Some(context);
            }
            if self.fast_disabled() || stop.load(Ordering::Acquire) {
                assert!(self.spin_remove_first(0));
                break;
            }
            let active = self.active_threads().load(Ordering::Acquire);
            let awake = self
                .word(unsafe { core::ptr::addr_of_mut!((*self.q()).num_awake_contexts) })
                .load(Ordering::Acquire);
            if awake < active
                && self
                    .active_threads()
                    .compare_exchange(active, active - 1, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            {
                *deactivated = Some(active - 1);
                assert!(self.spin_remove_first(0));
                break;
            }
            if self.spin_remove_first(self.deep_sleep) {
                break;
            }
            core::hint::spin_loop();
        }
        None
    }

    pub fn wait(self: &Arc<Self>, thread: &ThreadMessage, stop: &AtomicBool) -> Option<Context> {
        // syscall 回调已在等待中撤销 active 计数并因 Stop 返回时，
        // 外层执行循环不能再进入一次等待、重复撤销同一线程计数。
        if stop.load(Ordering::Acquire) {
            return None;
        }
        // 与 get_context 保持同一计数规则;取走上下文不额外消费 wake token。
        self.spinning_threads().fetch_add(1, Ordering::AcqRel);
        thread.state(raw::thread_state_THREAD_STATE_PREP);
        if let Some(context) = self.take(thread) {
            self.spinning_threads().fetch_sub(1, Ordering::AcqRel);
            return Some(context);
        }
        let mut deactivated = None;
        if !self.fast_disabled() {
            if let Some(context) = self.fast(thread, &mut deactivated, stop) {
                self.spinning_threads().fetch_sub(1, Ordering::AcqRel);
                return Some(context);
            }
        }
        let active =
            deactivated.unwrap_or_else(|| self.active_threads().fetch_sub(1, Ordering::AcqRel) - 1);
        self.spinning_threads().fetch_sub(1, Ordering::AcqRel);
        thread.state(raw::thread_state_THREAD_STATE_ASLEEP);
        if active < self.active_contexts().load(Ordering::Acquire) {
            if let Some(context) = self.take(thread) {
                thread.state(raw::thread_state_THREAD_STATE_PREP);
                self.active_threads().fetch_add(1, Ordering::AcqRel);
                return Some(context);
            }
        }
        while !stop.load(Ordering::Acquire) {
            if !self.decrement_wakeup() {
                let _ = sys::futex_wait(HostAddress(self.wakeups().as_ptr() as u64), 0);
                continue;
            }
            if let Some(context) = self.take(thread) {
                thread.state(raw::thread_state_THREAD_STATE_PREP);
                self.active_threads().fetch_add(1, Ordering::AcqRel);
                return Some(context);
            }
        }
        None
    }

    pub fn complete(&self, context: Context, thread: &ThreadMessage, state: u32) {
        self.active_contexts().fetch_sub(1, Ordering::AcqRel);
        context
            .word(unsafe { core::ptr::addr_of_mut!((*context.ptr()).last_thread_id) })
            .store(thread.id, Ordering::Release);
        context
            .wide(unsafe { core::ptr::addr_of_mut!((*context.ptr()).state_changed_time) })
            .store(sys::ticks(), Ordering::Release);
        let state_word = context.word(unsafe { core::ptr::addr_of_mut!((*context.ptr()).state) });
        state_word.store(state, Ordering::Release);
        context
            .word(unsafe { core::ptr::addr_of_mut!((*context.ptr()).thread_id) })
            .store(INVALID_THREAD, Ordering::Release);
        if context
            .word(unsafe { core::ptr::addr_of_mut!((*context.ptr()).sentry_fast_path) })
            .load(Ordering::Acquire)
            == 0
        {
            let _ = sys::futex_wake(HostAddress(state_word.as_ptr() as u64), 1);
        }
    }
}

/// 队列 CAS 后的唯一 payload 所有者。complete 消耗此值,再也不能读它。
pub struct Context {
    owner: Arc<Queue>,
    id: ContextId,
}

impl Context {
    fn ptr(&self) -> *mut raw::thread_context {
        self.owner.contexts.ptr(self.id.0 as usize * CONTEXT_STRIDE)
    }
    fn word(&self, field: *mut u32) -> &AtomicU32 {
        unsafe { AtomicU32::from_ptr(field) }
    }
    fn wide(&self, field: *mut u64) -> &AtomicU64 {
        unsafe { AtomicU64::from_ptr(field) }
    }
    pub fn id(&self) -> ContextId {
        self.id
    }
    pub fn address(&self) -> HostAddress {
        HostAddress(self.ptr() as u64)
    }
    pub fn interrupt_address(&self) -> HostAddress {
        HostAddress(unsafe { core::ptr::addr_of_mut!((*self.ptr()).interrupt) } as u64)
    }
    pub fn consume_interrupt(&self) -> bool {
        self.word(unsafe { core::ptr::addr_of_mut!((*self.ptr()).interrupt) })
            .swap(0, Ordering::AcqRel)
            != 0
    }
    pub fn interrupt(&self) -> bool {
        self.word(unsafe { core::ptr::addr_of_mut!((*self.ptr()).interrupt) })
            .load(Ordering::Acquire)
            != 0
    }
    pub fn load_image(&self) -> GuestImage {
        let p = self.ptr();
        let mut image = GuestImage::default();
        // 这些字段由 sentry 发布队列前写入,当前 Context 独占 payload。
        unsafe {
            let regs = core::ptr::read_volatile(core::ptr::addr_of!((*p).ptregs));
            image.regs = regs.regs;
            image.sp = regs.sp;
            image.pc = regs.pc;
            image.pstate = regs.pstate;
            let fp = core::ptr::addr_of!((*p).fpstate).cast::<u8>();
            image.fpsr = core::ptr::read_unaligned(fp.cast::<u32>());
            image.fpcr = core::ptr::read_unaligned(fp.add(4).cast::<u32>());
            core::ptr::copy_nonoverlapping(fp.add(8), image.vectors.as_mut_ptr().cast(), 512);
            image.tpidr = core::ptr::read_volatile(core::ptr::addr_of!((*p).tls));
        }
        image
    }
    pub fn deposit(&self, image: &GuestImage, signo: i32) {
        let p = self.ptr();
        unsafe {
            core::ptr::write_volatile(
                core::ptr::addr_of_mut!((*p).ptregs),
                raw::user_regs_struct {
                    regs: image.regs,
                    sp: image.sp,
                    pc: image.pc,
                    pstate: image.pstate,
                },
            );
            let fp = core::ptr::addr_of_mut!((*p).fpstate).cast::<u8>();
            core::ptr::write_unaligned(fp.cast::<u32>(), image.fpsr);
            core::ptr::write_unaligned(fp.add(4).cast::<u32>(), image.fpcr);
            core::ptr::copy_nonoverlapping(image.vectors.as_ptr().cast(), fp.add(8), 512);
            core::ptr::write_volatile(core::ptr::addr_of_mut!((*p).fpstate_changed), 1);
            core::ptr::write_volatile(core::ptr::addr_of_mut!((*p).tls), image.tpidr);
            core::ptr::write_volatile(core::ptr::addr_of_mut!((*p).signo), i64::from(signo));
            core::ptr::write_volatile(core::ptr::addr_of_mut!((*p).err), 0);
            core::ptr::write_bytes(core::ptr::addr_of_mut!((*p).siginfo), 0, 1);
            (*p).siginfo.__bindgen_anon_1.__bindgen_anon_1.si_signo = signo;
        }
    }
    pub fn deposit_fault(&self, image: &GuestImage, info: &[u8; 128], error: u64) {
        let signo = i32::from_ne_bytes(info[..4].try_into().expect("信号编号"));
        self.deposit(image, signo);
        unsafe {
            core::ptr::copy_nonoverlapping(
                info.as_ptr(),
                core::ptr::addr_of_mut!((*self.ptr()).siginfo).cast(),
                128,
            );
            core::ptr::write_volatile(core::ptr::addr_of_mut!((*self.ptr()).err), error);
        }
    }
}

pub struct ThreadMessage {
    owner: Arc<Region>,
    offset: usize,
    logical_context_region: u64,
    pub id: u32,
}
impl ThreadMessage {
    pub fn new(owner: Arc<Region>, offset: usize, id: u32, logical_context_region: u64) -> Self {
        let _ = owner.ptr::<raw::sysmsg>(offset);
        Self {
            owner,
            offset,
            id,
            logical_context_region,
        }
    }
    fn ptr(&self) -> *mut raw::sysmsg {
        self.owner.ptr(self.offset)
    }
    pub fn state(&self, state: u32) {
        unsafe { AtomicU32::from_ptr(core::ptr::addr_of_mut!((*self.ptr()).state)) }
            .store(state, Ordering::Release);
    }
    pub fn load_state(&self) -> u32 {
        unsafe { AtomicU32::from_ptr(core::ptr::addr_of_mut!((*self.ptr()).state)) }
            .load(Ordering::Acquire)
    }
    fn context(&self, id: ContextId) {
        unsafe { AtomicU64::from_ptr(core::ptr::addr_of_mut!((*self.ptr()).context).cast()) }
            .store(
                self.logical_context_region + u64::from(id.0) * CONTEXT_STRIDE as u64,
                Ordering::Release,
            );
    }
    pub fn running(&self) {
        self.state(raw::thread_state_THREAD_STATE_NONE);
    }
}

pub struct SyscallMessage {
    owner: Arc<Region>,
}
#[derive(Clone, Copy)]
pub struct Request {
    pub sequence: u32,
    pub number: u64,
    pub arguments: [u64; 6],
}

impl SyscallMessage {
    pub fn new(owner: Arc<Region>) -> Result<Self, &'static str> {
        if owner.length() < 8192 {
            return Err("syscall 消息必须有两页");
        }
        Ok(Self { owner })
    }
    fn request(&self) -> *mut raw::syscall_sentry_message {
        self.owner.ptr(0)
    }
    fn state(&self) -> &AtomicU32 {
        unsafe { AtomicU32::from_ptr(core::ptr::addr_of_mut!((*self.request()).state)) }
    }
    pub fn wait(&self, expected: u32, stop: &AtomicBool) -> Option<Request> {
        while !stop.load(Ordering::Acquire) {
            let current = self.state().load(Ordering::Acquire);
            if current == expected {
                let request = self.request();
                return Some(Request {
                    sequence: current,
                    number: unsafe {
                        core::ptr::read_volatile(core::ptr::addr_of!((*request).sysno))
                    },
                    arguments: unsafe {
                        core::ptr::read_volatile(core::ptr::addr_of!((*request).args))
                    },
                });
            }
            let _ = sys::futex_wait(HostAddress(self.state().as_ptr() as u64), current);
        }
        None
    }
    pub fn respond(&self, value: i64, stop: &AtomicBool) {
        unsafe { AtomicU64::from_ptr(self.owner.ptr::<u64>(4096)) }
            .store(value as u64, Ordering::Release);
        // 上游回复不改变序号;必须等 sentry 真正进入 futex_wait 后唤醒。
        while !stop.load(Ordering::Acquire) {
            let result = sys::futex_wake(HostAddress(self.state().as_ptr() as u64), 1);
            if result > 0 {
                break;
            }
            assert!(result >= 0, "syscall 回复 futex 失败");
            core::hint::spin_loop();
        }
    }
    pub fn stop_waiter(&self) {
        let _ = sys::futex_wake(HostAddress(self.state().as_ptr() as u64), 1);
    }

    /// 探针中的 sentry 端使用同一份 ABI,不另造测试调度协议。
    #[cfg(feature = "probe")]
    pub fn call(&self, number: u64, args: [u64; 6]) -> i64 {
        let request = self.request();
        unsafe {
            core::ptr::write_volatile(core::ptr::addr_of_mut!((*request).sysno), number);
            core::ptr::write_volatile(core::ptr::addr_of_mut!((*request).args), args);
        }
        let sequence = self.state().fetch_add(1, Ordering::Release).wrapping_add(1);
        sys::futex_wake(HostAddress(self.state().as_ptr() as u64), 1);
        loop {
            let result = sys::futex_wait(HostAddress(self.state().as_ptr() as u64), sequence);
            if result == 0 {
                break;
            }
            assert!(
                result == -i64::from(libc::EINTR) || result == -i64::from(libc::EAGAIN),
                "消息探针 futex 失败: {result}"
            );
        }
        unsafe { AtomicU64::from_ptr(self.owner.ptr::<u64>(4096)) }.load(Ordering::Acquire) as i64
    }
}

#[cfg(feature = "probe")]
pub struct Producer {
    queue: Arc<Region>,
    contexts: Arc<Region>,
}
#[cfg(feature = "probe")]
impl Producer {
    pub fn new(queue: Arc<Region>, contexts: Arc<Region>) -> Result<Self, &'static str> {
        if queue.length() < QUEUE_BYTES || contexts.length() < CONTEXT_BYTES {
            return Err("生产者映射不完整");
        }
        let result = Self { queue, contexts };
        let q = result.queue.ptr::<raw::context_queue>(0);
        unsafe { AtomicU32::from_ptr(core::ptr::addr_of_mut!((*q).fast_path_disabled)) }
            .store(1, Ordering::Release);
        Ok(result)
    }
    pub fn publish(&self, id: u32, image: &GuestImage) {
        assert!(id < CONTEXTS as u32);
        let context = self
            .contexts
            .ptr::<raw::thread_context>(id as usize * CONTEXT_STRIDE);
        unsafe {
            core::ptr::write_bytes(context, 0, 1);
            (*context).ptregs = raw::user_regs_struct {
                regs: image.regs,
                sp: image.sp,
                pc: image.pc,
                pstate: image.pstate,
            };
            (*context).tls = image.tpidr;
            (*context).thread_id = INVALID_THREAD;
            (*context).fpstate_changed = 1;
            core::ptr::copy_nonoverlapping(
                image.fpsr.to_ne_bytes().as_ptr(),
                (*context).fpstate.as_mut_ptr(),
                4,
            );
            core::ptr::copy_nonoverlapping(
                image.fpcr.to_ne_bytes().as_ptr(),
                (*context).fpstate.as_mut_ptr().add(4),
                4,
            );
            core::ptr::copy_nonoverlapping(
                image.vectors.as_ptr().cast::<u8>(),
                (*context).fpstate.as_mut_ptr().add(8),
                512,
            );
        }
        let q = self.queue.ptr::<raw::context_queue>(0);
        unsafe {
            AtomicU32::from_ptr(core::ptr::addr_of_mut!((*q).num_active_contexts))
                .fetch_add(1, Ordering::AcqRel);
            AtomicU32::from_ptr(core::ptr::addr_of_mut!((*q).num_awake_contexts))
                .fetch_add(1, Ordering::AcqRel);
            let end = AtomicU32::from_ptr(core::ptr::addr_of_mut!((*q).end));
            let index = end.load(Ordering::Acquire);
            let item = core::ptr::addr_of_mut!((*q).ringbuffer)
                .cast::<u64>()
                .add(index as usize % CONTEXTS);
            AtomicU64::from_ptr(item)
                .store((u64::from(index) << 32) | u64::from(id), Ordering::Release);
            end.store(index.wrapping_add(1), Ordering::Release);
            let wake = AtomicU32::from_ptr(core::ptr::addr_of_mut!((*q).num_threads_to_wakeup));
            wake.fetch_add(1, Ordering::Release);
            sys::futex_wake(HostAddress(wake.as_ptr() as u64), 1);
        }
    }
    pub fn wait(&self, id: u32) -> (u32, GuestImage, [u8; 128]) {
        let p = self
            .contexts
            .ptr::<raw::thread_context>(id as usize * CONTEXT_STRIDE);
        let state = unsafe { AtomicU32::from_ptr(core::ptr::addr_of_mut!((*p).state)) };
        let owner = unsafe { AtomicU32::from_ptr(core::ptr::addr_of_mut!((*p).thread_id)) };
        loop {
            if state.load(Ordering::Acquire) == raw::context_state_CONTEXT_STATE_NONE {
                sys::futex_wait(
                    HostAddress(state.as_ptr() as u64),
                    raw::context_state_CONTEXT_STATE_NONE,
                );
            } else if owner.load(Ordering::Acquire) != INVALID_THREAD {
                // state 先发布,thread_id 随后归还。等待完整归还后才允许
                // 探针复用 payload,不能与旧完成者的尾部写入竞争。
                core::hint::spin_loop();
            } else {
                break;
            }
        }
        let mut image = GuestImage::default();
        let mut info = [0; 128];
        unsafe {
            let regs = core::ptr::read_volatile(core::ptr::addr_of!((*p).ptregs));
            image.regs = regs.regs;
            image.sp = regs.sp;
            image.pc = regs.pc;
            image.pstate = regs.pstate;
            image.tpidr = (*p).tls;
            image.fpsr = core::ptr::read_unaligned((*p).fpstate.as_ptr().cast());
            image.fpcr = core::ptr::read_unaligned((*p).fpstate.as_ptr().add(4).cast());
            core::ptr::copy_nonoverlapping(
                (*p).fpstate.as_ptr().add(8),
                image.vectors.as_mut_ptr().cast::<u8>(),
                512,
            );
            core::ptr::copy_nonoverlapping(
                core::ptr::addr_of!((*p).siginfo).cast::<u8>(),
                info.as_mut_ptr(),
                128,
            );
        }
        let q = self.queue.ptr::<raw::context_queue>(0);
        unsafe { AtomicU32::from_ptr(core::ptr::addr_of_mut!((*q).num_awake_contexts)) }
            .fetch_sub(1, Ordering::AcqRel);
        (state.load(Ordering::Acquire), image, info)
    }
    pub fn interrupt(&self, id: u32) -> u32 {
        let p = self
            .contexts
            .ptr::<raw::thread_context>(id as usize * CONTEXT_STRIDE);
        unsafe { AtomicU32::from_ptr(core::ptr::addr_of_mut!((*p).interrupt)) }
            .store(1, Ordering::Release);
        unsafe { AtomicU32::from_ptr(core::ptr::addr_of_mut!((*p).thread_id)) }
            .load(Ordering::Acquire)
    }
    pub fn thread_id(&self, id: u32) -> u32 {
        let p = self
            .contexts
            .ptr::<raw::thread_context>(id as usize * CONTEXT_STRIDE);
        unsafe { AtomicU32::from_ptr(core::ptr::addr_of_mut!((*p).thread_id)) }
            .load(Ordering::Acquire)
    }
    pub fn last_thread_id(&self, id: u32) -> u32 {
        let p = self
            .contexts
            .ptr::<raw::thread_context>(id as usize * CONTEXT_STRIDE);
        unsafe { AtomicU32::from_ptr(core::ptr::addr_of_mut!((*p).last_thread_id)) }
            .load(Ordering::Acquire)
    }
    pub fn state(&self, id: u32) -> u32 {
        let p = self
            .contexts
            .ptr::<raw::thread_context>(id as usize * CONTEXT_STRIDE);
        unsafe { AtomicU32::from_ptr(core::ptr::addr_of_mut!((*p).state)) }.load(Ordering::Acquire)
    }
}
