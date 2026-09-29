//! 宿主 worker 进程内的 systrap 上下文执行端。
//!
//! Go/sentry 仍发布原版 contextQueue 和 ThreadContext。Rust 原生线程
//! 在本进程中取上下文；Frida Gum 只拦截客体指令和 SVC。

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
use crate::{
    binding::fault_sites::{self, FaultKind},
    cbinding::{gum, ndk_signals as ndk},
    guest_memory::logical_address,
};
#[cfg(not(feature = "direct-probes"))]
use core::sync::atomic::{AtomicPtr, AtomicU64};

const CONTEXT_STRIDE: usize = abi::ALLOCATED_SIZEOF_THREAD_CONTEXT_STRUCT as usize;
const NATIVE_STACK_BYTES: usize = 256 * 1024;
const NZCV_MASK: u64 = 0xf000_0000;
#[cfg(not(feature = "direct-probes"))]
const SEGV_MAPERR: i32 = 1; // Linux UAPI 的 siginfo.si_code。
#[cfg(not(feature = "direct-probes"))]
const GUM_EXCEPTION_BREAKPOINT: u32 = 7; // GumExceptionType 的公开枚举值。

static WORKER: OnceLock<&'static WorkerRuntime> = OnceLock::new();
#[cfg(not(feature = "direct-probes"))]
static NATIVE_THREADS: [AtomicPtr<ThreadState>; 128] =
    [const { AtomicPtr::new(ptr::null_mut()) }; 128];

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
    #[cfg(not(feature = "direct-probes"))]
    native_tid: i32,
    #[cfg(not(feature = "direct-probes"))]
    host_x18: u64,
    #[cfg(not(feature = "direct-probes"))]
    logical_sp_slot: *const u64,
    #[cfg(not(feature = "direct-probes"))]
    guest_tls_slot: *const u64,
    #[cfg(not(feature = "direct-probes"))]
    bad_guest_address_slot: *const u64,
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
fn registered_thread(tid: i32) -> Option<&'static ThreadState> {
    for slot in &NATIVE_THREADS {
        let current = slot.load(Ordering::Acquire);
        if !current.is_null() && unsafe { (*current).native_tid } == tid {
            return Some(unsafe { &*current });
        }
    }
    None
}

#[cfg(not(feature = "direct-probes"))]
fn can_fetch_first_instruction(host_pc: u64) -> bool {
    // 只在完整现场入口探测首条指令。跨进程读接口在页面不可读或空
    // memfd 越界时返回错误，不让 Gum 的解码器先触发无法回译的信号。
    let mut instruction = 0u32;
    let local = libc::iovec {
        iov_base: ptr::addr_of_mut!(instruction).cast(),
        iov_len: 4,
    };
    let remote = libc::iovec {
        iov_base: host_pc as usize as *mut c_void,
        iov_len: 4,
    };
    let pid = crate::sys::raw_syscall(libc::SYS_getpid as u64, [0; 6]);
    crate::sys::raw_syscall(
        libc::SYS_process_vm_readv as u64,
        [
            pid as u64,
            ptr::addr_of!(local) as u64,
            1,
            ptr::addr_of!(remote) as u64,
            1,
            0,
        ],
    ) == 4
}

#[cfg(not(feature = "direct-probes"))]
extern "C" fn fault_resume() -> ! {
    let thread = current_thread();
    let stalker = thread.worker.stalker();
    stalker.unfollow_current();
    let next = match thread
        .worker
        .queue
        .wait_next(thread.systrap_thread_id, &thread.worker.stop)
    {
        Ok(Some(next)) => next,
        _ => fatal(),
    };
    if !stalker.follow_current() {
        fatal();
    }
    thread.worker.enter(thread, next)
}

#[cfg(not(feature = "direct-probes"))]
unsafe extern "C" fn on_guest_exception(
    details: *mut gum::GumExceptionDetails,
    user: *mut c_void,
) -> i32 {
    if details.is_null() || user.is_null() {
        return 0;
    }
    let details = unsafe { &mut *details };
    let tid = crate::sys::raw_syscall(libc::SYS_gettid as u64, [0; 6]) as i32;
    let Some(thread) = registered_thread(tid) else {
        return 0;
    };
    if !ptr::eq(thread.worker, unsafe { &*user.cast::<WorkerRuntime>() }) {
        return 0;
    }
    let code_target = if details.type_ == GUM_EXCEPTION_BREAKPOINT {
        thread.code_fault_target.swap(u64::MAX, Ordering::AcqRel)
    } else {
        u64::MAX
    };
    let site = if code_target == u64::MAX {
        match fault_sites::lookup(details.context.pc) {
            Some(site) => Some(site),
            None => return 0,
        }
    } else {
        None
    };
    let Some(current) = thread.current.get() else {
        return 0;
    };
    if details.native_context.is_null()
        || thread.logical_sp_slot.is_null()
        || thread.guest_tls_slot.is_null()
        || thread.bad_guest_address_slot.is_null()
    {
        return 0;
    }
    let fault_addr = if code_target != u64::MAX {
        code_target
    } else {
        match site.unwrap().kind {
            FaultKind::Memory { .. } => match logical_address(details.memory.address as u64) {
                Some(address) => address,
                None => return 0,
            },
            FaultKind::Bounds { .. } => unsafe {
                ptr::read_volatile(thread.bad_guest_address_slot)
            },
            FaultKind::Unsupported => site.unwrap().source_pc,
            FaultKind::Code => site.unwrap().source_pc,
        }
    };
    let uc = unsafe { &*details.native_context.cast::<ndk::ucontext_t>() };
    let fp = uc
        .uc_mcontext
        .__reserved
        .as_ptr()
        .cast::<ndk::fpsimd_context>();
    if unsafe { (*fp).head.magic } != ndk::FPSIMD_MAGIC
        || unsafe { (*fp).head.size } as usize != core::mem::size_of::<ndk::fpsimd_context>()
    {
        return 0;
    }
    let shared = unsafe { &mut *current.as_ptr() };
    for index in 0..29 {
        shared.ptregs.regs[index] = details.context.x[index];
    }
    shared.ptregs.regs[29] = details.context.fp;
    shared.ptregs.regs[30] = details.context.lr;
    if let Some(fault_sites::FaultSite {
        kind:
            FaultKind::Memory {
                scratch_a,
                scratch_b,
                scratch_c,
                ..
            },
        ..
    }) = site
    {
        let saved = details.context.sp as *const u64;
        shared.ptregs.regs[scratch_a] = unsafe { ptr::read_volatile(saved) };
        shared.ptregs.regs[scratch_b] = unsafe { ptr::read_volatile(saved.add(1)) };
        if scratch_c != 31 {
            shared.ptregs.regs[scratch_c] = unsafe { ptr::read_volatile(saved.add(2)) };
        }
    }
    shared.ptregs.sp = unsafe { ptr::read_volatile(thread.logical_sp_slot) };
    shared.ptregs.pc = site.map_or(code_target, |site| site.source_pc);
    // Gum 的 Linux ARM64 ucontext 解析目前把 context.nzcv 固定为零。
    // 同步故障时以内核信号帧中的 PSTATE 为准，保留客体故障点的条件码。
    shared.ptregs.pstate =
        (shared.ptregs.pstate & !NZCV_MASK) | (uc.uc_mcontext.pstate & NZCV_MASK);
    shared.fpstate_changed = 1;
    unsafe {
        ptr::copy_nonoverlapping(
            ptr::addr_of!((*fp).fpsr).cast::<u8>(),
            shared.fpstate.as_mut_ptr(),
            8 + 32 * 16,
        );
    }
    shared.tls = unsafe { ptr::read_volatile(thread.guest_tls_slot) };
    let unsupported = site.is_some_and(|site| matches!(site.kind, FaultKind::Unsupported));
    let signal = if unsupported {
        libc::SIGILL
    } else {
        libc::SIGSEGV
    };
    shared.siginfo = unsafe { core::mem::zeroed() };
    unsafe {
        let common = &mut shared.siginfo.__bindgen_anon_1.__bindgen_anon_1;
        common.si_signo = signal;
        common.si_code = SEGV_MAPERR;
        common._sifields._sigfault._addr = fault_addr as *mut c_void;
    }
    shared.signo = i64::from(signal);
    shared.err = if let Some(site) = site {
        match site.kind {
            FaultKind::Memory { write, .. } | FaultKind::Bounds { write } => {
                0x9200_0007 | if write { 1 << 6 } else { 0 }
            }
            FaultKind::Unsupported => 0,
            FaultKind::Code => 0x8200_0007,
        }
    } else {
        0x8200_0007
    };
    if thread
        .worker
        .queue
        .complete(
            &current,
            thread.systrap_thread_id,
            abi::context_state_CONTEXT_STATE_FAULT,
        )
        .is_err()
    {
        return 0;
    }
    details.context.pc = fault_resume as *const () as u64;
    details.context.sp = thread._native_stack.top;
    details.context.x[18] = thread.host_x18;
    1
}

#[cfg(not(feature = "direct-probes"))]
unsafe extern "C" fn on_code_mapping_fault(source: u64, target: u64, _data: *mut c_void) {
    let thread = current_thread();
    thread.code_fault_source.store(source, Ordering::Release);
    thread.code_fault_target.store(target, Ordering::Release);
}

#[cfg(not(feature = "direct-probes"))]
unsafe extern "C" fn validate_guest_code(native_target: u64, user: *mut c_void) -> i32 {
    if user.is_null() || guest_memory::logical_address(native_target).is_none() {
        return 0;
    }
    let worker = unsafe { &*user.cast::<WorkerRuntime>() };
    i32::from(
        worker.stalker().is_registered_code(native_target)
            && can_fetch_first_instruction(native_target),
    )
}

fn fatal() -> ! {
    // 故障的执行端不能安全续跑。宿主进程的监督者负责发现进程退出。
    unsafe { libc::_exit(125) }
}

impl WorkerRuntime {
    fn stalker(&self) -> &'static Stalker {
        self.stalker.get().copied().unwrap_or_else(|| fatal())
    }

    fn enter(&self, thread: &ThreadState, mut slot: ContextSlot) -> ! {
        loop {
            #[cfg(not(feature = "direct-probes"))]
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
                        common.si_code = SEGV_MAPERR;
                        common._sifields._sigfault._addr = pc as *mut c_void;
                    }
                    shared.err = 0x8200_0007;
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

#[cfg(not(feature = "direct-probes"))]
unsafe extern "C" fn on_safe_point_interrupt(cpu: *mut gum::GumCpuContext, user: *mut c_void) {
    if cpu.is_null() || user.is_null() {
        fatal();
    }
    let worker = unsafe { &*user.cast::<WorkerRuntime>() };
    let thread = current_thread();
    if !ptr::eq(worker, thread.worker) {
        fatal();
    }
    let Some(current) = thread.current.get() else {
        fatal();
    };
    let cpu = unsafe { &*cpu };
    let shared = unsafe { &mut *current.as_ptr() };
    shared.ptregs.regs[..29].copy_from_slice(&cpu.x);
    shared.ptregs.regs[29] = cpu.fp;
    shared.ptregs.regs[30] = cpu.lr;
    shared.ptregs.sp = unsafe { ptr::read_volatile(thread.logical_sp_slot) };
    shared.ptregs.pc = guest_memory::logical_address(cpu.pc).unwrap_or_else(|| fatal());
    shared.ptregs.pstate = (shared.ptregs.pstate & !NZCV_MASK) | (cpu.nzcv & NZCV_MASK);
    let fpsr: u64;
    let fpcr: u64;
    unsafe {
        asm!("mrs {value}, fpsr", value = out(reg) fpsr);
        asm!("mrs {value}, fpcr", value = out(reg) fpcr);
    }
    shared.fpstate[..4].copy_from_slice(&(fpsr as u32).to_le_bytes());
    shared.fpstate[4..8].copy_from_slice(&(fpcr as u32).to_le_bytes());
    for (index, vector) in cpu.v.iter().enumerate() {
        shared.fpstate[8 + index * 16..8 + (index + 1) * 16].copy_from_slice(&unsafe { vector.q });
    }
    shared.fpstate_changed = 1;
    shared.tls = unsafe { ptr::read_volatile(thread.guest_tls_slot) };
    shared.siginfo = unsafe { core::mem::zeroed() };
    shared.siginfo.__bindgen_anon_1.__bindgen_anon_1.si_signo = libc::SIGCHLD;
    shared.signo = i64::from(libc::SIGCHLD);
    shared.err = 0;
    if worker
        .queue
        .complete(
            &current,
            thread.systrap_thread_id,
            abi::context_state_CONTEXT_STATE_FAULT,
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
    thread.pending.set(Some(next));
    if !worker.stalker().request_switch() {
        fatal();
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
    #[cfg(not(feature = "direct-probes"))]
    let native_tid = crate::sys::raw_syscall(libc::SYS_gettid as u64, [0; 6]) as i32;
    #[cfg(not(feature = "direct-probes"))]
    let host_x18 = {
        let value: u64;
        unsafe { asm!("mov {value}, x18", value = out(reg) value, options(nomem, nostack)) };
        value
    };
    if !stalker.set_native_stack(native_stack.top) {
        fatal();
    }
    let state = Box::leak(Box::new(ThreadState {
        worker,
        systrap_thread_id: index as u32,
        #[cfg(not(feature = "direct-probes"))]
        native_tid,
        #[cfg(not(feature = "direct-probes"))]
        host_x18,
        #[cfg(not(feature = "direct-probes"))]
        logical_sp_slot: crate::binding::logical_sp_slot(),
        #[cfg(not(feature = "direct-probes"))]
        guest_tls_slot: crate::binding::guest_tls_slot(),
        #[cfg(not(feature = "direct-probes"))]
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
        #[cfg(not(feature = "direct-probes"))]
        code_fault_source: AtomicU64::new(0),
        #[cfg(not(feature = "direct-probes"))]
        code_fault_target: AtomicU64::new(u64::MAX),
        _native_stack: native_stack,
        _alt_stack: alt_stack,
    }));
    THREAD.with(|slot| slot.set(state));
    #[cfg(not(feature = "direct-probes"))]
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

fn bootlog(stage: &str) {
    // 启动阶段计时,常驻且极少量:每次 worker 进程引导仅数条。
    // logcat 侧用 `adb logcat -s rosetta` 观察,时间戳为 CLOCK_MONOTONIC 毫秒。
    unsafe extern "C" {
        fn __android_log_write(prio: i32, tag: *const u8, text: *const u8) -> i32;
    }
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    let ms = ts.tv_sec * 1000 + ts.tv_nsec / 1_000_000;
    let text = std::ffi::CString::new(format!("{} {} pid={}", ms, stage, std::process::id()))
        .expect("bootlog 文本");
    unsafe {
        __android_log_write(4, c"rosetta".as_ptr().cast(), text.as_ptr().cast());
    }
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
) -> Result<(), &'static str> {
    bootlog("worker.start");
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
    bootlog("worker.stalker");
    runtime
        .stalker
        .set(stalker)
        .map_err(|_| "worker Gum Stalker 重复设置")?;
    if !stalker.configure_dispatch(dispatch as *const () as usize as u64) {
        return Err("worker 原生调度入口设置失败");
    }
    #[cfg(not(feature = "direct-probes"))]
    if !stalker.configure_safe_point_handler(on_safe_point_interrupt) {
        return Err("worker Gum 安全点设置失败");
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
        if !stalker.configure_code_validator(Some(validate_guest_code), user) {
            return Err("worker Gum 代码页校验设置失败");
        }
        let exceptor = unsafe { gum::gum_exceptor_obtain() };
        if exceptor.is_null() {
            return Err("worker Gum 故障入口不可用");
        }
        unsafe { gum::gum_exceptor_add(exceptor, Some(on_guest_exception), user) };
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
