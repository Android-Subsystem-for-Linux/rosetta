//! 宿主 worker 进程内的 systrap 上下文执行端。
//!
//! Go/sentry 仍发布原版 contextQueue 和 ThreadContext。Rust 原生线程
//! 在本进程中取上下文；Frida Gum 只拦截客体指令和 SVC。

use core::{
    ffi::c_void,
    ptr::{self, NonNull},
    sync::atomic::AtomicBool,
};
use std::{
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::{Mutex, OnceLock},
    thread::JoinHandle,
};

use crate::{
    binding::Stalker,
    cbinding::sysmsg as abi,
    error::Error,
    fd_courier,
    systrap::{ContextSlot, QueueView},
};

use crate::cbinding::gum;
use crate::guest_memory;

mod exception;
mod safepoint;
mod syscall;
mod thread;

use exception::{can_fetch_first_instruction, on_code_mapping_fault, on_guest_exception, validate_guest_code};
use safepoint::{dispatch, on_safe_point_interrupt};
use syscall::on_syscall;
use thread::run_thread;

const CONTEXT_STRIDE: usize = abi::ALLOCATED_SIZEOF_THREAD_CONTEXT_STRUCT as usize;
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

struct SharedMapping {
    base: NonNull<c_void>,
    bytes: usize,
}

impl SharedMapping {
    fn from_fd(fd: i32, bytes: usize) -> Result<Self, Error> {
        if fd < 0 || bytes == 0 {
            return Err(Error::Mapping("worker 共享 FD 或映射大小非法"));
        }
        let mut stat: libc::stat = unsafe { core::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut stat) } != 0 || stat.st_size < bytes as i64 {
            return Err(Error::Mapping("worker 共享 FD 容量不足"));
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
            return Err(Error::Mapping("worker 共享 FD 映射失败"));
        }
        Ok(Self {
            base: NonNull::new(base).ok_or(Error::Mapping("worker 共享 FD 映射为空"))?,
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

fn fatal() -> ! {
    // 故障的执行端不能安全续跑。宿主进程的监督者负责发现进程退出。
    unsafe { libc::_exit(crate::consts::FATAL_EXIT_CODE) }
}

impl WorkerRuntime {
    fn stalker(&self) -> &'static Stalker {
        self.stalker.get().copied().unwrap_or_else(|| fatal())
    }

    fn enter(&self, thread: &thread::ThreadState, mut slot: ContextSlot) -> ! {
        loop {
            {
                let shared = unsafe { &mut *slot.as_ptr() };
                let pc = shared.ptregs.pc;
                let host = guest_memory::host_address(pc, 4);
                if host.is_none_or(|address| !can_fetch_first_instruction(address)) {
                    shared.signo = i64::from(libc::SIGSEGV);
                    shared.siginfo = unsafe { core::mem::zeroed() };
                    unsafe {
                        let common = &mut shared.siginfo.__bindgen_anon_1.__bindgen_anon_1;
                        common.si_signo = libc::SIGSEGV;
                        common.si_code = crate::consts::SEGV_MAPERR;
                        common._sifields._sigfault._addr = pc as *mut c_void;
                    }
                    shared.err = crate::consts::ESR_INSN_ABORT;
                    if self
                        .queue
                        .complete(
                            &slot,
                            thread.systrap_thread_id,
                            abi::context_state_CONTEXT_STATE_FAULT,
                        )
                        .is_err()
                    {
                        fatal();
                    }
                    slot = match self.queue.wait_next(thread.systrap_thread_id, &self.stop) {
                        Ok(Some(next)) => next,
                        _ => fatal(),
                    };
                    continue;
                }
            }
            break;
        }
        thread.current.set(Some(slot));
        thread.pending.set(None);
        let stalker = self.stalker();
        stalker.clear_switch();
        let shared = unsafe { &*slot.as_ptr() };
        crate::binding::set_interrupt_flag_ptr(ptr::addr_of!(shared.interrupt));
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

/// 临时诊断(P0 fork 挂起):上下文拾取轨迹。用完回收。
pub(crate) fn diag_take(thread_id: u32, ctx_id: u32) {
    log::info!("{} diag.take tid={} ctx={} pid={}",
        monotonic_ms(), thread_id, ctx_id, std::process::id());
}

/// 临时诊断(P0):complete 的循环内容——state/pc/x8(syscall 号)/signo/err。
pub(crate) fn diag_complete(thread_id: u32, state: u32, ctx: *const crate::cbinding::sysmsg::thread_context) {
    let shared = unsafe { &*ctx };
    let fault_addr = unsafe { shared.siginfo.__bindgen_anon_1.__bindgen_anon_1._sifields._sigfault._addr as u64 };
    log::info!(
        "{} diag.complete tid={} state={} pc={:#x} x8={} signo={} err={:#x} addr={:#x} pid={}",
        monotonic_ms(), thread_id, state, shared.ptregs.pc,
        shared.ptregs.regs[8], shared.signo, shared.err, fault_addr, std::process::id());
}

fn bootlog(stage: &str) {
    // 启动阶段计时,常驻且极少量:每次 worker 进程引导仅数条。
    // logcat 侧用 `adb logcat -s rosetta` 观察,时间戳为 CLOCK_MONOTONIC 毫秒。
    log::info!("{} {} pid={}", monotonic_ms(), stage, std::process::id());
}

fn monotonic_ms() -> i64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec * 1000 + ts.tv_nsec / 1_000_000
}

fn init_log() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // android_log 0.1.3 无 init_once;重复初始化返回 Err 时静默(幂等)。
        let _ = android_log::init("rosetta");
    });
}

/// 启动本 worker 进程内的原生执行线程。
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
) -> Result<(), Error> {
    init_log();
    bootlog("worker.start");
    if WORKER.get().is_some()
        || native_threads == 0
        || native_threads > 128
        || queue_bytes < core::mem::size_of::<abi::context_queue>()
        || context_bytes < CONTEXT_STRIDE * (abi::MAX_GUEST_CONTEXTS as usize + 1)
    {
        return Err(Error::Mapping("worker 共享映射或线程数非法"));
    }
    let view = unsafe { QueueView::new(queue, contexts) }
        .ok_or(Error::Mapping("worker 映射未对齐"))?;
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
        return Err(Error::Mapping("worker 入口现场区映射失败"));
    }
    let runtime = Box::new(WorkerRuntime {
        queue: view,
        stop: AtomicBool::new(false),
        _signal_frames: NonNull::new(entry.cast())
            .ok_or(Error::Mapping("worker 信号区为空"))?,
        threads: Mutex::new(Vec::new()),
        stalker: OnceLock::new(),
    });
    let user = (&*runtime as *const WorkerRuntime)
        .cast_mut()
        .cast::<c_void>();
    let handle = crate::rosetta_stalker_init(Some(on_syscall), user);
    if handle.is_null() {
        unsafe { libc::munmap(entry, entry_bytes) };
        return Err(Error::Stalker("worker Gum Stalker 初始化失败"));
    }
    // SAFETY: the process-global Stalker is published once and lives until exit.
    let stalker = unsafe { &*handle.cast::<Stalker>() };
    let runtime: &'static WorkerRuntime = Box::leak(runtime);
    bootlog("worker.stalker");
    runtime
        .stalker
        .set(stalker)
        .map_err(|_| Error::Stalker("worker Gum Stalker 重复设置"))?;
    if !stalker.configure_dispatch(dispatch as *const () as usize as u64) {
        return Err(Error::Stalker("worker 原生调度入口设置失败"));
    }
    if !stalker.configure_safe_point_handler(on_safe_point_interrupt) {
        return Err(Error::Stalker("worker Gum 安全点设置失败"));
    }
    {
        let (lo, hi) = guest_memory::host_bounds()
            .ok_or(Error::Mapping("worker 客体地址窗未预留"))?;
        if !stalker.set_guest_domain(lo, hi) {
            return Err(Error::Stalker("worker 客体地址域设置失败"));
        }
        if !stalker.configure_code_mapping(0, lo, hi - lo, Some(on_code_mapping_fault), user) {
            return Err(Error::Stalker("worker Gum 代码地址映射设置失败"));
        }
        if !stalker.configure_code_validator(Some(validate_guest_code), user) {
            return Err(Error::Stalker("worker Gum 代码页校验设置失败"));
        }
        let exceptor = unsafe { gum::gum_exceptor_obtain() };
        if exceptor.is_null() {
            return Err(Error::Stalker("worker Gum 故障入口不可用"));
        }
        unsafe { gum::gum_exceptor_add(exceptor, Some(on_guest_exception), user) };
    }
    WORKER.set(runtime).map_err(|_| Error::Reason("worker 重复启动"))?;
    let mut handles = runtime.threads.lock().expect("worker 线程表损坏");
    for index in 0..native_threads {
        let handle = std::thread::Builder::new()
            .name(format!("rosetta-guest-{index}"))
            .spawn(move || run_thread(runtime, index))
            .map_err(|_| Error::Reason("worker 原生线程创建失败"))?;
        handles.push(handle);
    }
    bootlog("worker.threads");
    Ok(())
}

/// 把 sentry 传来的三个 memfd 映射到本 worker PID，随后启动原版
/// 履行 detach:置 stop 并唤醒全部等待线程(置位者补 FUTEX_WAKE)。
pub fn request_stop() {
    if let Some(worker) = WORKER.get() {
        worker.stop.store(true, core::sync::atomic::Ordering::Release);
        worker.queue.wake_all();
    }
}

/// systrap 队列执行端。所有传入 FD 都由调用方继续持有；仅映射和
/// 复制后的 courier socket 随 worker 进程存活。
///
/// # Safety
/// FD 必须来自已经通过同 UID 会合的当前 sentry；该进程终身只调用一次。
pub unsafe fn start_from_fds(
    queue_fd: i32,
    contexts_fd: i32,
    syscall_fd: i32,
    courier_fd: i32,
    native_threads: usize,
) -> Result<(), Error> {
    if WORKER.get().is_some() || native_threads == 0 || native_threads > 128 {
        return Err(Error::Reason("worker 已启动或线程数非法"));
    }
    let queue_bytes = core::mem::size_of::<abi::context_queue>();
    let context_bytes = CONTEXT_STRIDE
        .checked_mul(abi::MAX_GUEST_CONTEXTS as usize + 1)
        .ok_or(Error::Mapping("worker 上下文区大小溢出"))?;
    let syscall_bytes = 8192;
    let queue = SharedMapping::from_fd(queue_fd, queue_bytes)?;
    let contexts = SharedMapping::from_fd(contexts_fd, context_bytes)?;
    let syscall = SharedMapping::from_fd(syscall_fd, syscall_bytes)?;
    let (guest_lo, guest_hi) = crate::guest_memory::bounds()
        .ok_or(Error::Mapping("worker 客体地址窗未预留"))?;
    if !fd_courier::check_same_uid(courier_fd) {
        return Err(Error::Courier("worker 有序 FD 通道 UID 不匹配"));
    }
    let copied_courier = if courier_fd >= 0 {
        unsafe { libc::fcntl(courier_fd, libc::F_DUPFD_CLOEXEC, 0) }
    } else {
        -1
    };
    if copied_courier < 0 {
        return Err(Error::Courier("worker FD 通道复制失败"));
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
    .ok_or(Error::Queue("worker syscallThread 共享页非法"))?;
    if let Err(reason) = unsafe {
        start(
            queue.as_ptr(),
            queue_bytes,
            contexts.as_ptr(),
            context_bytes,
            native_threads,
        )
    } {
        log::error!("worker 启动失败: {reason}");
        // start 可能已发布单例并创建原生线程；映射此时不能回收。
        fatal();
    }
    // WorkerRuntime 已在进程内发布。此后共享页必须存活到进程退出。
    core::mem::forget(queue);
    core::mem::forget(contexts);
    core::mem::forget(syscall);
    let stop = &WORKER.get().ok_or(Error::Reason("worker 执行端未发布"))?.stop;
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
