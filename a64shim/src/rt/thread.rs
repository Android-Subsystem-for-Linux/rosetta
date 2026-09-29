//! 原生执行线程:线程注册表、独立栈与首个上下文拾取。

use core::{
    cell::UnsafeCell,
    ffi::c_void,
    ptr::{self, NonNull},
    sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering},
};
use std::cell::Cell;

use super::{WorkerRuntime, bootlog, fatal};
use crate::{
    binding::EntryFrame,
    context_restore::AltStack,
    systrap::ContextSlot,
};

const NATIVE_STACK_BYTES: usize = 256 * 1024;

static NATIVE_THREADS: [AtomicPtr<ThreadState>; 128] =
    [const { AtomicPtr::new(ptr::null_mut()) }; 128];

thread_local! {
    static THREAD: Cell<*mut ThreadState> = const { Cell::new(ptr::null_mut()) };
}

pub(super) struct NativeStack {
    base: NonNull<c_void>,
    bytes: usize,
    pub(super) top: u64,
}

impl NativeStack {
    fn new() -> Option<Self> {
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let guard = usize::try_from(page).ok()?;
        let bytes = guard.checked_add(NATIVE_STACK_BYTES)?;
        let base = unsafe {
            libc::mmap(
                ptr::null_mut(),
                bytes,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if base == libc::MAP_FAILED {
            return None;
        }
        if unsafe { libc::mprotect(base, guard, libc::PROT_NONE) } != 0 {
            unsafe { libc::munmap(base, bytes) };
            return None;
        }
        let top = (base as usize + bytes) as u64;
        Some(Self {
            base: NonNull::new(base)?,
            bytes,
            top,
        })
    }
}

impl Drop for NativeStack {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.base.as_ptr(), self.bytes) };
    }
}

pub(super) struct ThreadState {
    pub(super) worker: &'static WorkerRuntime,
    pub(super) systrap_thread_id: u32,
    native_tid: i32,
    pub(super) host_x18: u64,
    pub(super) logical_sp_slot: *const u64,
    pub(super) guest_tls_slot: *const u64,
    pub(super) bad_guest_address_slot: *const u64,
    pub(super) entry: UnsafeCell<EntryFrame>,
    pub(super) current: Cell<Option<ContextSlot>>,
    pub(super) pending: Cell<Option<ContextSlot>>,
    pub(super) code_fault_source: AtomicU64,
    pub(super) code_fault_target: AtomicU64,
    pub(super) _native_stack: NativeStack,
    _alt_stack: AltStack,
}

pub(super) fn current_thread() -> &'static ThreadState {
    let ptr = THREAD.with(Cell::get);
    if ptr.is_null() {
        fatal();
    }
    // SAFETY: the thread owns this leaked Box until the process exits.
    unsafe { &*ptr }
}

pub(super) fn registered_thread(tid: i32) -> Option<&'static ThreadState> {
    for slot in &NATIVE_THREADS {
        let current = slot.load(Ordering::Acquire);
        if !current.is_null() && unsafe { (*current).native_tid } == tid {
            return Some(unsafe { &*current });
        }
    }
    None
}

pub(super) fn run_thread(worker: &'static WorkerRuntime, index: usize) {
    let Some(native_stack) = NativeStack::new() else {
        fatal();
    };
    let Ok(alt_stack) = AltStack::new() else {
        fatal();
    };
    let stalker = worker.stalker();
    let native_tid = crate::sys::raw_syscall(libc::SYS_gettid as u64, [0; 6]) as i32;
    let host_x18 = crate::arch::read_x18();
    if !stalker.set_native_stack(native_stack.top) {
        fatal();
    }
    let state = Box::leak(Box::new(ThreadState {
        worker,
        systrap_thread_id: index as u32,
        native_tid,
        host_x18,
        logical_sp_slot: crate::binding::logical_sp_slot(),
        guest_tls_slot: crate::binding::guest_tls_slot(),
        bad_guest_address_slot: crate::binding::bad_guest_address_slot(),
        entry: UnsafeCell::new(EntryFrame {
            x: [0; 31],
            sp: 0,
            pc: 0,
            nzcv: 0,
            fpsr: 0,
            fpcr: 0,
            v: [[0; 16]; 32],
        }),
        current: Cell::new(None),
        pending: Cell::new(None),
        code_fault_source: AtomicU64::new(0),
        code_fault_target: AtomicU64::new(u64::MAX),
        _native_stack: native_stack,
        _alt_stack: alt_stack,
    }));
    THREAD.with(|slot| slot.set(state));
    NATIVE_THREADS[index].store(state, Ordering::Release);
    if !stalker.follow_current() {
        fatal();
    }
    if index == 0 {
        bootlog("worker.followed");
    }
    worker.queue.register_thread();
    let first = match worker.queue.wait_next(index as u32, &worker.stop) {
        Ok(Some(next)) => next,
        _ => fatal(),
    };
    // 进程级一次性:任何线程拿到本进程第一个上下文即记;thread0 的另行
    // 保留作参照。区分"队列拾取延迟"与"首段客体执行耗时"。
    static FIRST_PICKUP: AtomicBool = AtomicBool::new(false);
    if !FIRST_PICKUP.swap(true, Ordering::Relaxed) {
        bootlog("worker.first-pickup");
    }
    if index == 0 {
        bootlog("worker.first-context");
    }
    worker.enter(state, first)
}
