//! Android Service 进程内的 systrap 上下文执行端。
//!
//! Go/sentry 仍发布原版 contextQueue 和 ThreadContext。Rust 原生线程
//! 在本 Service PID 内取上下文；Frida Gum 只拦截客体指令和 SVC。

use core::{
    arch::asm,
    cell::UnsafeCell,
    ffi::c_void,
    ptr::{self, NonNull},
    sync::atomic::{AtomicBool, Ordering},
};
use std::{
    cell::Cell,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::{Mutex, OnceLock},
    thread::{self, JoinHandle},
};

use crate::{
    binding::{EntryFrame, RosettaSyscallFrame, Stalker},
    cbinding::sysmsg as abi,
    context_restore::{self, AltStack},
    fd_courier,
    systrap::{ContextSlot, QueueView},
};

#[cfg(not(feature = "direct-probes"))]
use crate::guest_memory;
#[cfg(not(feature = "direct-probes"))]
use core::sync::atomic::AtomicU64;

const CONTEXT_STRIDE: usize = abi::ALLOCATED_SIZEOF_THREAD_CONTEXT_STRUCT as usize;
const NATIVE_STACK_BYTES: usize = 256 * 1024;
const NZCV_MASK: u64 = 0xf000_0000;

static WORKER: OnceLock<&'static WorkerRuntime> = OnceLock::new();

pub fn register_code(start: u64, len: u64) -> bool {
    WORKER
        .get()
        .is_some_and(|worker| worker.stalker().register_code(start, len))
}

pub fn invalidate_code(start: u64, len: u64) -> bool {
    WORKER
        .get()
        .is_some_and(|worker| worker.stalker().invalidate_code(start, len))
}

pub fn unregister_code(start: u64, len: u64) -> bool {
    #[cfg(test)]
    if WORKER.get().is_none() {
        // syscall_thread 的单元探针只验证原版请求页握手。
        return true;
    }
    WORKER
        .get()
        .is_some_and(|worker| worker.stalker().unregister_code(start, len))
}

thread_local! {
    static THREAD: Cell<*mut ThreadState> = const { Cell::new(ptr::null_mut()) };
}

struct WorkerRuntime {
    queue: QueueView,
    stop: AtomicBool,
    _signal_frames: NonNull<u8>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    stalker: OnceLock<&'static Stalker>,
}

// SAFETY: each native executor owns a distinct entry frame. QueueView uses
// atomic shared-memory words; the mapping outlives every executor thread.
unsafe impl Send for WorkerRuntime {}
unsafe impl Sync for WorkerRuntime {}

struct NativeStack {
    base: NonNull<c_void>,
    bytes: usize,
    top: u64,
}

struct SharedMapping {
    base: NonNull<c_void>,
    bytes: usize,
}

impl SharedMapping {
    fn from_fd(fd: i32, bytes: usize) -> Result<Self, &'static str> {
        if fd < 0 || bytes == 0 {
            return Err("worker 共享 FD 或映射大小非法");
        }
        let mut stat: libc::stat = unsafe { core::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut stat) } != 0 || stat.st_size < bytes as i64 {
            return Err("worker 共享 FD 容量不足");
        }
        let base = unsafe {
            libc::mmap(
                ptr::null_mut(),
                bytes,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if base == libc::MAP_FAILED {
            return Err("worker 共享 FD 映射失败");
        }
        Ok(Self {
            base: NonNull::new(base).ok_or("worker 共享 FD 映射为空")?,
            bytes,
        })
    }

    fn as_ptr(&self) -> *mut c_void {
        self.base.as_ptr()
    }
}

impl Drop for SharedMapping {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.base.as_ptr(), self.bytes) };
    }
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

struct ThreadState {
    worker: &'static WorkerRuntime,
    systrap_thread_id: u32,
    entry: UnsafeCell<EntryFrame>,
    current: Cell<Option<ContextSlot>>,
    pending: Cell<Option<ContextSlot>>,
    #[cfg(not(feature = "direct-probes"))]
    code_fault_source: AtomicU64,
    #[cfg(not(feature = "direct-probes"))]
    code_fault_target: AtomicU64,
    _native_stack: NativeStack,
    _alt_stack: AltStack,
}

fn current_thread() -> &'static ThreadState {
    let ptr = THREAD.with(Cell::get);
    if ptr.is_null() {
        fatal();
    }
    // SAFETY: the thread owns this leaked Box until the process exits.
    unsafe { &*ptr }
}

#[cfg(not(feature = "direct-probes"))]
unsafe extern "C" fn on_code_mapping_fault(source: u64, target: u64, _data: *mut c_void) {
    let thread = current_thread();
    thread.code_fault_source.store(source, Ordering::Release);
    thread.code_fault_target.store(target, Ordering::Release);
}

fn fatal() -> ! {
    // A broken guest executor cannot continue safely. The Service shell sees
    // process death and releases its owner lock; no guest child survives.
    unsafe { libc::_exit(125) }
}

impl WorkerRuntime {
    fn stalker(&self) -> &'static Stalker {
        self.stalker.get().copied().unwrap_or_else(|| fatal())
    }

    fn enter(&self, thread: &ThreadState, slot: ContextSlot) -> ! {
        thread.current.set(Some(slot));
        thread.pending.set(None);
        let stalker = self.stalker();
        stalker.clear_switch();
        let shared = unsafe { &*slot.as_ptr() };
        let frame = unsafe { &mut *thread.entry.get() };
        frame.x = shared.ptregs.regs;
        frame.sp = shared.ptregs.sp;
        frame.pc = shared.ptregs.pc;
        frame.nzcv = shared.ptregs.pstate & NZCV_MASK;
        frame.fpsr = u32::from_le_bytes(shared.fpstate[..4].try_into().unwrap()) as u64;
        frame.fpcr = u32::from_le_bytes(shared.fpstate[4..8].try_into().unwrap()) as u64;
        for (index, vector) in frame.v.iter_mut().enumerate() {
            vector.copy_from_slice(&shared.fpstate[8 + index * 16..8 + (index + 1) * 16]);
        }
        stalker.set_guest_tls(shared.tls);
        if !stalker.set_logical_sp(frame.sp) {
            fatal();
        }
        #[cfg(feature = "direct-probes")]
        let host_pc = frame.pc;
        #[cfg(not(feature = "direct-probes"))]
        let host_pc = guest_memory::host_address(frame.pc, 4).unwrap_or_else(|| fatal());
        if !stalker.prepare_public_entry(host_pc, frame) {
            fatal();
        }
        // Gum 跟踪当前原生线程的普通间接调用；目标块前缀恢复全部客体
        // 通用与向量寄存器，硬件 SP 始终属于原生线程。
        let guest: unsafe extern "C" fn() = unsafe { core::mem::transmute(host_pc as usize) };
        unsafe { guest() };
        fatal()
    }
}

extern "C" fn dispatch() -> ! {
    let thread = current_thread();
    let stalker = thread.worker.stalker();
    stalker.clear_switch();
    let Some(next) = thread.pending.take() else {
        fatal();
    };
    thread.worker.enter(thread, next)
}

unsafe extern "C" fn on_syscall(frame: *mut RosettaSyscallFrame, user: *mut c_void) {
    let frame = unsafe { &mut *frame };
    let worker = unsafe { &*user.cast::<WorkerRuntime>() };
    let thread = current_thread();
    if !ptr::eq(worker, thread.worker) {
        fatal();
    }
    let Some(current) = thread.current.get() else {
        fatal();
    };
    let shared = unsafe { &mut *current.as_ptr() };
    let fpsr: u64;
    let fpcr: u64;
    unsafe {
        asm!("mrs {value}, fpsr", value = out(reg) fpsr);
        asm!("mrs {value}, fpcr", value = out(reg) fpcr);
    }
    let guest_tls = worker.stalker().guest_tls();
    #[cfg(feature = "direct-probes")]
    let next_pc = frame.pc.wrapping_add(4);
    #[cfg(not(feature = "direct-probes"))]
    let next_pc = guest_memory::logical_address(frame.pc)
        .and_then(|pc| pc.checked_add(4))
        .unwrap_or_else(|| fatal());
    let old_pstate = shared.ptregs.pstate;
    shared.ptregs.regs = frame.x;
    shared.ptregs.sp = frame.sp;
    shared.ptregs.pc = next_pc;
    shared.ptregs.pstate = (old_pstate & !NZCV_MASK) | (frame.nzcv & NZCV_MASK);
    let submitted_pstate = shared.ptregs.pstate;
    shared.fpstate[..4].copy_from_slice(&(fpsr as u32).to_le_bytes());
    shared.fpstate[4..8].copy_from_slice(&(fpcr as u32).to_le_bytes());
    for (index, vector) in frame.v.iter().enumerate() {
        shared.fpstate[8 + index * 16..8 + (index + 1) * 16].copy_from_slice(vector);
    }
    shared.fpstate_changed = 1;
    shared.tls = guest_tls;
    if worker
        .queue
        .complete(
            &current,
            thread.systrap_thread_id,
            abi::context_state_CONTEXT_STATE_SYSCALL_TRAP,
        )
        .is_err()
    {
        fatal();
    }
    let next = match worker
        .queue
        .wait_next(thread.systrap_thread_id, &worker.stop)
    {
        Ok(Some(next)) => next,
        _ => fatal(),
    };
    if next.id == current.id
        && can_resume_same(
            unsafe { &*next.as_ptr() },
            frame,
            next_pc,
            submitted_pstate,
            fpsr as u32,
            fpcr as u32,
            guest_tls,
        )
    {
        frame.x[0] = unsafe { (*next.as_ptr()).ptregs.regs[0] };
        return;
    }
    thread.pending.set(Some(next));
    if !worker.stalker().request_switch() {
        fatal();
    }
}

fn can_resume_same(
    shared: &abi::thread_context,
    before: &RosettaSyscallFrame,
    next_pc: u64,
    pstate: u64,
    fpsr: u32,
    fpcr: u32,
    tls: u64,
) -> bool {
    if shared.ptregs.pc != next_pc
        || shared.ptregs.sp != before.sp
        || shared.ptregs.pstate != pstate
        || shared.ptregs.regs[1..] != before.x[1..]
        || shared.tls != tls
        || shared.signo != 0
        || shared.interrupt != 0
        || shared.fpstate[..4] != fpsr.to_le_bytes()
        || shared.fpstate[4..8] != fpcr.to_le_bytes()
    {
        return false;
    }
    before
        .v
        .iter()
        .enumerate()
        .all(|(index, vector)| shared.fpstate[8 + index * 16..8 + (index + 1) * 16] == *vector)
}

fn run_thread(worker: &'static WorkerRuntime, index: usize) {
    let Some(native_stack) = NativeStack::new() else {
        fatal();
    };
    let Ok(alt_stack) = AltStack::new() else {
        fatal();
    };
    let stalker = worker.stalker();
    if !stalker.set_native_stack(native_stack.top) {
        fatal();
    }
    let state = Box::leak(Box::new(ThreadState {
        worker,
        systrap_thread_id: index as u32,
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
        #[cfg(not(feature = "direct-probes"))]
        code_fault_source: AtomicU64::new(0),
        #[cfg(not(feature = "direct-probes"))]
        code_fault_target: AtomicU64::new(0),
        _native_stack: native_stack,
        _alt_stack: alt_stack,
    }));
    THREAD.with(|slot| slot.set(state));
    if !stalker.follow_current() {
        fatal();
    }
    worker.queue.register_thread();
    let first = match worker.queue.wait_next(index as u32, &worker.stop) {
        Ok(Some(next)) => next,
        _ => fatal(),
    };
    worker.enter(state, first)
}

/// 启动本 Android Service PID 内的原生执行线程。
///
/// # Safety
/// 调用方须确保两个共享映射在进程退出前有效且大小满足原版 systrap
/// 布局；`queue` 与 `contexts` 来自同一 gVisor 地址空间的会合。
pub unsafe fn start(
    queue: *mut c_void,
    queue_bytes: usize,
    contexts: *mut c_void,
    context_bytes: usize,
    native_threads: usize,
) -> Result<(), &'static str> {
    if WORKER.get().is_some()
        || native_threads == 0
        || native_threads > 128
        || queue_bytes < core::mem::size_of::<abi::context_queue>()
        || context_bytes < CONTEXT_STRIDE * (abi::MAX_GUEST_CONTEXTS as usize + 1)
    {
        return Err("worker 共享映射或线程数非法");
    }
    let view = unsafe { QueueView::new(queue, contexts) }.ok_or("worker 映射未对齐")?;
    let entry_bytes = CONTEXT_STRIDE * native_threads;
    let entry = unsafe {
        libc::mmap(
            ptr::null_mut(),
            entry_bytes,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if entry == libc::MAP_FAILED {
        return Err("worker 入口现场区映射失败");
    }
    let runtime = Box::new(WorkerRuntime {
        queue: view,
        stop: AtomicBool::new(false),
        _signal_frames: NonNull::new(entry.cast()).ok_or("worker 信号区为空")?,
        threads: Mutex::new(Vec::new()),
        stalker: OnceLock::new(),
    });
    let user = (&*runtime as *const WorkerRuntime)
        .cast_mut()
        .cast::<c_void>();
    let handle = crate::rosetta_stalker_init(Some(on_syscall), user);
    if handle.is_null() {
        unsafe { libc::munmap(entry, entry_bytes) };
        return Err("worker Gum Stalker 初始化失败");
    }
    // SAFETY: the process-global Stalker is published once and lives until exit.
    let stalker = unsafe { &*handle.cast::<Stalker>() };
    let runtime: &'static WorkerRuntime = Box::leak(runtime);
    runtime
        .stalker
        .set(stalker)
        .map_err(|_| "worker Gum Stalker 重复设置")?;
    if !stalker.configure_dispatch(dispatch as *const () as usize as u64) {
        return Err("worker 原生调度入口设置失败");
    }
    #[cfg(not(feature = "direct-probes"))]
    {
        let (lo, hi) = guest_memory::host_bounds().ok_or("worker 客体地址窗未预留")?;
        if !stalker.set_guest_domain(lo, hi) {
            return Err("worker 客体地址域设置失败");
        }
        if !stalker.configure_code_mapping(0, lo, hi - lo, Some(on_code_mapping_fault), user) {
            return Err("worker Gum 代码地址映射设置失败");
        }
    }
    let mut signal_ready = false;
    for signo in 40..=63 {
        if context_restore::install(signo, entry, entry_bytes).is_ok() {
            signal_ready = true;
            break;
        }
    }
    if !signal_ready {
        return Err("worker 没有可用的实时信号");
    }
    WORKER.set(runtime).map_err(|_| "worker 重复启动")?;
    let mut handles = runtime.threads.lock().expect("worker 线程表损坏");
    for index in 0..native_threads {
        let handle = thread::Builder::new()
            .name(format!("rosetta-guest-{index}"))
            .spawn(move || run_thread(runtime, index))
            .map_err(|_| "worker 原生线程创建失败")?;
        handles.push(handle);
    }
    Ok(())
}

/// 把 sentry 传来的三个 memfd 映射到本 Service PID，随后启动原版
/// systrap 队列执行端。所有传入 FD 都由调用方继续持有；仅映射和
/// 复制后的 courier socket 随 Service 进程存活。
///
/// # Safety
/// FD 必须来自已经通过同 UID 会合的当前 sentry；该进程终身只调用一次。
pub unsafe fn start_from_fds(
    queue_fd: i32,
    contexts_fd: i32,
    syscall_fd: i32,
    courier_fd: i32,
    native_threads: usize,
) -> Result<(), &'static str> {
    if WORKER.get().is_some() || native_threads == 0 || native_threads > 128 {
        return Err("worker 已启动或线程数非法");
    }
    let queue_bytes = core::mem::size_of::<abi::context_queue>();
    let context_bytes = CONTEXT_STRIDE
        .checked_mul(abi::MAX_GUEST_CONTEXTS as usize + 1)
        .ok_or("worker 上下文区大小溢出")?;
    let syscall_bytes = 8192;
    let queue = SharedMapping::from_fd(queue_fd, queue_bytes)?;
    let contexts = SharedMapping::from_fd(contexts_fd, context_bytes)?;
    let syscall = SharedMapping::from_fd(syscall_fd, syscall_bytes)?;
    let (guest_lo, guest_hi) = crate::guest_memory::bounds().ok_or("worker 客体地址窗未预留")?;
    if !fd_courier::check_same_uid(courier_fd) {
        return Err("worker 有序 FD 通道 UID 不匹配");
    }
    let copied_courier = if courier_fd >= 0 {
        unsafe { libc::fcntl(courier_fd, libc::F_DUPFD_CLOEXEC, 0) }
    } else {
        -1
    };
    if copied_courier < 0 {
        return Err("worker FD 通道复制失败");
    }
    let courier = unsafe { OwnedFd::from_raw_fd(copied_courier) };
    let response = unsafe { syscall.as_ptr().byte_add(4096) };
    let executor = unsafe {
        crate::syscall_thread::SyscallExecutor::new(
            syscall.as_ptr(),
            response,
            guest_lo,
            guest_hi,
            courier.as_raw_fd(),
        )
    }
    .ok_or("worker syscallThread 共享页非法")?;
    if let Err(reason) = unsafe {
        start(
            queue.as_ptr(),
            queue_bytes,
            contexts.as_ptr(),
            context_bytes,
            native_threads,
        )
    } {
        eprintln!("worker 启动失败: {reason}");
        // start 可能已发布单例并创建原生线程；映射此时不能回收。
        fatal();
    }
    // WorkerRuntime 已在进程内发布。此后共享页必须存活到进程退出。
    core::mem::forget(queue);
    core::mem::forget(contexts);
    core::mem::forget(syscall);
    let stop = &WORKER.get().ok_or("worker 执行端未发布")?.stop;
    if std::thread::Builder::new()
        .name("rosetta-syscall".into())
        .spawn(move || {
            if executor.serve(stop).is_err() {
                fatal();
            }
            drop(courier);
        })
        .is_err()
    {
        fatal();
    }
    Ok(())
}
