//! 进程信号处置和线程身份登记。信号侧只读固定表和故障索引,
//! 写线程私有现场及原子标记,不分配、不等待、不进入业务运行时。

use crate::{
    abi::{HostAddress, engine::EngineTlb},
    arena::lifecycle::ExecutableCache,
    translate::ValueLocation,
};
use core::{
    ffi::c_void,
    pin::Pin,
    ptr,
    sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU64, AtomicUsize, Ordering},
};
use ndk_sys as ndk;
use std::{
    marker::PhantomData,
    rc::Rc,
    sync::{Arc, Mutex, OnceLock},
};

pub const INTERRUPT: u32 = 1;
pub const PAUSE: u32 = 2;
pub const STOP: u32 = 4;
const THREADS: usize = 128;
const SIGNALS: [i32; 7] = [
    libc::SIGCHLD,
    libc::SIGSEGV,
    libc::SIGBUS,
    libc::SIGILL,
    libc::SIGTRAP,
    libc::SIGFPE,
    libc::SIGSYS,
];

#[repr(C)]
struct SignalThread {
    tid: AtomicI32,
    padding: u32,
    tlb: AtomicPtr<EngineTlb>,
    cache: AtomicPtr<ExecutableCache>,
    interrupt: AtomicPtr<super::sys::SignalPipe>,
}
static REGISTRY: [SignalThread; THREADS] = [const {
    SignalThread {
        tid: AtomicI32::new(0),
        padding: 0,
        tlb: AtomicPtr::new(ptr::null_mut()),
        cache: AtomicPtr::new(ptr::null_mut()),
        interrupt: AtomicPtr::new(ptr::null_mut()),
    }
}; THREADS];

struct OldAction {
    ready: AtomicBool,
    reset: AtomicBool,
    // 已发布处置不可变,两次安装交接之间用原子指针切换。旧值
    // 进程寿命内保留,signal reader 不会与 oldact 写入发生数据竞争。
    value: AtomicPtr<ndk::sigaction>,
}
const SIGNAL_COUNT: usize = 64;
static OLD: [OldAction; SIGNAL_COUNT] = [const {
    OldAction {
        ready: AtomicBool::new(false),
        reset: AtomicBool::new(false),
        value: AtomicPtr::new(ptr::null_mut()),
    }
}; SIGNAL_COUNT];
static INSTALL: Mutex<bool> = Mutex::new(false);
static CONTROL_READERS: AtomicUsize = AtomicUsize::new(0);
static SIGACTION: AtomicUsize = AtomicUsize::new(0);
// 冷发布期间固定登记表,让旧内核的信号确认不与线程退出/复用竞争。
static REGISTRY_LIFECYCLE: Mutex<()> = Mutex::new(());
static CODE_SYNC_CORE: OnceLock<bool> = OnceLock::new();
static CODE_SYNC_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// 指定 libc 模块解析公开的 sigaction,避免在 ART 的用户链之后才
/// 进入入口桩。信号入口先恢复宿主 x18,非 guest 信号再转回原处置。
fn resolve_sigaction() -> Result<(), SignalError> {
    let module = unsafe { libc::dlopen(c"libc.so".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if module.is_null() {
        return Err(SignalError::Os(libc::ENOENT));
    }
    let function = unsafe { libc::dlsym(module, c"sigaction".as_ptr()) };
    if function.is_null() {
        unsafe { libc::dlclose(module) };
        return Err(SignalError::Os(libc::ENOSYS));
    }
    // 与安装后的 handler 同寿命。初始化只在 INSTALL 互斥区执行。
    SIGACTION.store(function as usize, Ordering::Release);
    Ok(())
}

unsafe fn sigaction(signo: i32, action: *const ndk::sigaction, old: *mut ndk::sigaction) -> i32 {
    let address = SIGACTION.load(Ordering::Acquire);
    if address == 0 {
        return -1;
    }
    let function: crate::cbinding::bionic::a64_sigaction_fn =
        unsafe { core::mem::transmute(address) };
    unsafe { function.expect("已解析 libc sigaction")(signo, action, old) }
}

#[derive(Debug, thiserror::Error)]
pub enum SignalError {
    #[error("信号注册表已满")]
    Full,
    #[error("信号登记必须由真实原生线程执行")]
    Identity,
    #[error("信号操作失败: {0}")]
    Os(i32),
}

pub struct Registration<'a> {
    index: usize,
    tlb: Pin<&'a mut EngineTlb>,
    _cache: Arc<ExecutableCache>,
    _thread: PhantomData<Rc<()>>,
    _mask: ControlSignalMask,
    _interrupt: Option<Box<super::sys::SignalPipe>>,
}

impl Registration<'_> {
    pub fn tlb(&self) -> &EngineTlb {
        self.tlb.as_ref().get_ref()
    }
}
impl Drop for Registration<'_> {
    fn drop(&mut self) {
        let _lifecycle = REGISTRY_LIFECYCLE.lock().expect("信号登记生命周期损坏");
        let _blocked = ControlSignalMask::change(libc::SIG_BLOCK).expect("控制信号屏蔽失败");
        // 同一线程上的 handler 已经返回才可能运行 Drop;清 tid 后新的
        // 信号不能再取得这一条目的私有指针。
        // -2 表示回收中,新登记者不能在旧控制读者退出前复用。
        REGISTRY[self.index].tid.store(-2, Ordering::SeqCst);
        while CONTROL_READERS.load(Ordering::SeqCst) != 0 {
            std::thread::yield_now();
        }
        REGISTRY[self.index]
            .tlb
            .store(ptr::null_mut(), Ordering::Release);
        REGISTRY[self.index]
            .cache
            .store(ptr::null_mut(), Ordering::Release);
        REGISTRY[self.index]
            .interrupt
            .store(ptr::null_mut(), Ordering::Release);
        REGISTRY[self.index].tid.store(0, Ordering::Release);
        // Close the receiver and free its buffer while SIGCHLD is still blocked.
        drop(self._interrupt.take());
    }
}

/// Cache 已完成 dc/ic/dsb,入口槽尚未发布。共享代码的执行核也必须
/// 经过上下文同步;LDAR 本身不负责刷新另一个核已预取的指令。
pub fn synchronize_publication(cache: &ExecutableCache) -> Result<(), std::io::Error> {
    if *CODE_SYNC_CORE.get_or_init(super::sys::register_code_sync) {
        return super::sys::synchronize_code_cores();
    }
    synchronize_by_signal(cache)
}

fn synchronize_by_signal(cache: &ExecutableCache) -> Result<(), std::io::Error> {
    let _lifecycle = REGISTRY_LIFECYCLE.lock().expect("信号登记生命周期损坏");
    let current = super::sys::native_tid();
    let sequence = CODE_SYNC_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let mut targets = Vec::new();
    for slot in &REGISTRY {
        let tid = slot.tid.load(Ordering::Acquire);
        if tid <= 0 || tid == current || !std::ptr::eq(slot.cache.load(Ordering::Acquire), cache) {
            continue;
        }
        let tlb = slot.tlb.load(Ordering::Acquire);
        if tlb.is_null() {
            continue;
        }
        unsafe {
            (*tlb).code_sync_request.store(sequence, Ordering::Release);
        }
        let result = super::sys::syscall(
            libc::SYS_tgkill as u64,
            [
                super::sys::pid() as u64,
                tid as u64,
                libc::SIGCHLD as u64,
                0,
                0,
                0,
            ],
        );
        if result != 0 {
            return Err(std::io::Error::from_raw_os_error(-result as i32));
        }
        targets.push(tlb);
    }
    for target in targets {
        while unsafe { (*target).code_sync_ack.load(Ordering::Acquire) } != sequence {
            std::thread::yield_now();
        }
    }
    // 新线程只能在此锁释放后登记,随后从带 ISB 的完整入口进入。
    Ok(())
}

#[cfg(feature = "probe")]
pub fn probe_signal_synchronization(cache: &ExecutableCache) -> Result<(), std::io::Error> {
    synchronize_by_signal(cache)
}

#[cfg(feature = "probe")]
pub fn publication_mode() -> &'static str {
    if *CODE_SYNC_CORE.get_or_init(super::sys::register_code_sync) {
        "membarrier"
    } else {
        "signal"
    }
}

/// 控制线程只接触登记表中的原子字段,不读取或修改 guest payload。
pub fn request(cache: &ExecutableCache, bits: u32) {
    CONTROL_READERS.fetch_add(1, Ordering::SeqCst);
    for slot in &REGISTRY {
        let tid = slot.tid.load(Ordering::SeqCst);
        if tid <= 0 || !std::ptr::eq(slot.cache.load(Ordering::Acquire), cache) {
            continue;
        }
        let tlb = slot.tlb.load(Ordering::Acquire);
        if !tlb.is_null() {
            unsafe {
                (*tlb).pending.fetch_or(bits, Ordering::Release);
            }
        }
        let _ = super::sys::syscall(
            libc::SYS_tgkill as u64,
            [
                super::sys::pid() as u64,
                tid as u64,
                libc::SIGCHLD as u64,
                0,
                0,
                0,
            ],
        );
    }
    CONTROL_READERS.fetch_sub(1, Ordering::SeqCst);
}

/// 只供探针确认执行者已跨过原生入口,避免仅观察到队列领取就发中断。
#[cfg(feature = "probe")]
pub fn guest_running(cache: &ExecutableCache, id: u32) -> bool {
    CONTROL_READERS.fetch_add(1, Ordering::SeqCst);
    let mut running = false;
    for slot in &REGISTRY {
        if slot.tid.load(Ordering::SeqCst) <= 0
            || !core::ptr::eq(slot.cache.load(Ordering::Acquire), cache)
        {
            continue;
        }
        let tlb = slot.tlb.load(Ordering::Acquire);
        if !tlb.is_null() && unsafe { (*tlb).handle.sysmsg_id == id } {
            running = unsafe { (*tlb).in_guest.load(Ordering::Acquire) != 0 };
            break;
        }
    }
    CONTROL_READERS.fetch_sub(1, Ordering::SeqCst);
    running
}

pub fn clear(cache: &ExecutableCache, bits: u32) {
    CONTROL_READERS.fetch_add(1, Ordering::SeqCst);
    for slot in &REGISTRY {
        if slot.tid.load(Ordering::SeqCst) <= 0
            || !std::ptr::eq(slot.cache.load(Ordering::Acquire), cache)
        {
            continue;
        }
        let tlb = slot.tlb.load(Ordering::Acquire);
        if !tlb.is_null() {
            unsafe {
                (*tlb).pending.fetch_and(!bits, Ordering::AcqRel);
            }
        }
    }
    CONTROL_READERS.fetch_sub(1, Ordering::SeqCst);
}

pub fn register(
    tlb: Pin<&mut EngineTlb>,
    cache: Arc<ExecutableCache>,
    interrupt: super::sys::SignalPipe,
) -> Result<Registration<'_>, SignalError> {
    let _lifecycle = REGISTRY_LIFECYCLE.lock().expect("信号登记生命周期损坏");
    let mask = ControlSignalMask::change(libc::SIG_UNBLOCK)?;
    let mut interrupt = Box::new(interrupt);
    let tid = super::sys::native_tid();
    if tid <= 0 || tid != tlb.handle.native_tid {
        return Err(SignalError::Identity);
    }
    for (index, slot) in REGISTRY.iter().enumerate() {
        if slot
            .tid
            .compare_exchange(0, -1, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            continue;
        }
        slot.tlb.store(
            tlb.as_ref().get_ref() as *const EngineTlb as *mut EngineTlb,
            Ordering::Relaxed,
        );
        slot.cache.store(
            Arc::as_ptr(&cache) as *mut ExecutableCache,
            Ordering::Relaxed,
        );
        slot.interrupt.store(&mut *interrupt, Ordering::Relaxed);
        slot.tid.store(tid, Ordering::Release);
        return Ok(Registration {
            index,
            tlb,
            _cache: cache,
            _thread: PhantomData,
            _mask: mask,
            _interrupt: Some(interrupt),
        });
    }
    Err(SignalError::Full)
}

// pthread_create 继承调用方的信号掩码。仅为 dedicated executor
// 线程解除控制信号的屏蔽,不修改宿主其他信号的屏蔽策略。
struct ControlSignalMask(u64);
impl ControlSignalMask {
    fn change(operation: i32) -> Result<Self, SignalError> {
        let bit = 1u64 << (libc::SIGCHLD - 1);
        let mut old = 0u64;
        let result = super::sys::syscall(
            libc::SYS_rt_sigprocmask as u64,
            [
                operation as u64,
                &bit as *const u64 as u64,
                &mut old as *mut u64 as u64,
                8,
                0,
                0,
            ],
        );
        if result < 0 {
            return Err(SignalError::Os(-result as i32));
        }
        Ok(Self(old))
    }
}
impl Drop for ControlSignalMask {
    fn drop(&mut self) {
        super::sys::syscall(
            libc::SYS_rt_sigprocmask as u64,
            [
                libc::SIG_SETMASK as u64,
                &self.0 as *const u64 as u64,
                0,
                8,
                0,
                0,
            ],
        );
    }
}

#[cfg(feature = "probe")]
pub fn probe_with_control_signal<T>(callback: impl FnOnce() -> T) -> Result<T, SignalError> {
    let _mask = ControlSignalMask::change(libc::SIG_UNBLOCK)?;
    Ok(callback())
}

pub fn install() -> Result<(), SignalError> {
    let mut installed = INSTALL.lock().expect("信号安装状态损坏");
    if *installed {
        return Ok(());
    }
    resolve_sigaction()?;
    let mut changed = Vec::new();
    for signo in 1..=SIGNAL_COUNT as i32 {
        if matches!(signo, libc::SIGKILL | libc::SIGSTOP) {
            continue;
        }
        let mut old: ndk::sigaction = unsafe { core::mem::zeroed() };
        if unsafe { sigaction(signo, ptr::null(), &mut old) } != 0 {
            // libc 保留信号不能经公开 sigaction 使用;不干预它们。
            if !SIGNALS.contains(&signo) {
                continue;
            }
            let error = last_error();
            rollback(&changed);
            return Err(error);
        }
        let handler = unsafe { ptr::addr_of!(old.__bindgen_anon_1).cast::<usize>().read() };
        if !SIGNALS.contains(&signo) && handler <= 1 {
            continue;
        }
        let index = signo as usize - 1;
        OLD[index]
            .value
            .store(Box::into_raw(Box::new(old)), Ordering::Release);
        OLD[index].reset.store(false, Ordering::Relaxed);
        OLD[index].ready.store(true, Ordering::Release);
        let mut action: ndk::sigaction = unsafe { core::mem::zeroed() };
        action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
        if signo != libc::SIGCHLD {
            action.sa_flags |= old.sa_flags & libc::SA_RESTART;
        }
        action.sa_mask.sig[0] = SIGNALS
            .iter()
            .fold(0u64, |mask, s| mask | (1u64 << (s - 1)));
        action.__bindgen_anon_1.sa_sigaction = Some(entry);
        // 安装时的实际 oldact 才是处置权交接结果,查询仅为失败防御。
        let mut previous: ndk::sigaction = unsafe { core::mem::zeroed() };
        if unsafe { sigaction(signo, &action, &mut previous) } != 0 {
            let error = last_error();
            rollback(&changed);
            return Err(error);
        }
        OLD[index]
            .value
            .store(Box::into_raw(Box::new(previous)), Ordering::Release);
        changed.push(signo);
    }
    *installed = true;
    Ok(())
}

fn rollback(signals: &[i32]) {
    for signo in signals.iter().rev().copied() {
        let previous = unsafe { &*OLD[signo as usize - 1].value.load(Ordering::Acquire) };
        unsafe {
            sigaction(signo, previous, ptr::null_mut());
        }
    }
}

fn last_error() -> SignalError {
    SignalError::Os(
        std::io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::EIO),
    )
}

/// 每条 Rust 原生线程独立持有,不能移交到别的线程。卸载时恢复原栈。
pub struct AltStack {
    base: *mut c_void,
    length: usize,
    old: ndk::stack_t,
    _thread: PhantomData<Rc<()>>,
}
impl AltStack {
    pub fn install() -> Result<Self, SignalError> {
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if page != 4096 {
            return Err(SignalError::Os(libc::EINVAL));
        }
        let length = 128 * 1024 + 8192;
        let base = unsafe {
            libc::mmap(
                ptr::null_mut(),
                length,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if base == libc::MAP_FAILED {
            return Err(last_error());
        }
        let usable = unsafe { base.byte_add(4096) };
        if unsafe { libc::mprotect(usable, length - 8192, libc::PROT_READ | libc::PROT_WRITE) } != 0
        {
            unsafe {
                libc::munmap(base, length);
            }
            return Err(last_error());
        }
        let stack = ndk::stack_t {
            ss_sp: usable,
            ss_size: (length - 8192) as u64,
            ss_flags: 0,
        };
        let mut old: ndk::stack_t = unsafe { core::mem::zeroed() };
        if unsafe { ndk::sigaltstack(&stack, &mut old) } != 0 {
            unsafe {
                libc::munmap(base, length);
            }
            return Err(last_error());
        }
        Ok(Self {
            base,
            length,
            old,
            _thread: PhantomData,
        })
    }
}
impl Drop for AltStack {
    fn drop(&mut self) {
        unsafe {
            ndk::sigaltstack(&self.old, ptr::null_mut());
            libc::munmap(self.base, self.length);
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn entry(_signo: i32, _info: *mut ndk::siginfo, _context: *mut c_void) {
    core::arch::naked_asm!(
        "hint #38","sub sp, sp, #64","stp x0, x1, [sp, #0]","stp x2, x30, [sp, #16]","str x18, [sp, #32]","str x29, [sp, #40]",
        "mov x8, #178","svc #0",
        "adrp x3, {registry}","add x3, x3, :lo12:{registry}","mov x5, #{threads}",
        "2:","ldar w4, [x3]","cmp w4, w0","b.eq 3f","add x3, x3, #{stride}","subs x5, x5, #1","b.ne 2b",
        "mov x3, xzr","mov x4, xzr","b 4f",
        "3:","mov x4, x3","ldr x3, [x3, #8]","ldr x18, [x3, #{host_x18}]",
        "add x5, x3, #{in_guest}","ldar w5, [x5]","cbz w5, 4f",
        "ldr x5, [x3, #{host_sp}]","ldr x29, [x5, #80]",
        "4:","ldp x0, x1, [sp, #0]","ldr x2, [sp, #16]","bl {dispatch}",
        "ldr x18, [sp, #32]","ldr x29, [sp, #40]","ldr x30, [sp, #24]","add sp, sp, #64","ret",
        registry=sym REGISTRY,dispatch=sym dispatch,threads=const THREADS,stride=const core::mem::size_of::<SignalThread>(),host_x18=const crate::abi::engine::HOST_X18,
        host_sp=const crate::abi::engine::HOST_SP,in_guest=const crate::abi::engine::IN_GUEST);
}

#[cfg(not(target_arch = "aarch64"))]
unsafe extern "C" fn entry(signo: i32, info: *mut ndk::siginfo, context: *mut c_void) {
    unsafe {
        dispatch(signo, info, context, ptr::null_mut(), ptr::null_mut());
    }
}

unsafe extern "C" fn dispatch(
    signo: i32,
    info: *mut ndk::siginfo,
    frame: *mut c_void,
    tlb: *mut EngineTlb,
    slot: *const SignalThread,
) {
    if matches!(signo, libc::SIGSEGV | libc::SIGBUS)
        && !frame.is_null()
        && !info.is_null()
        && unsafe { (*info).__bindgen_anon_1.__bindgen_anon_1.si_code } > 0
    {
        let context = unsafe { &mut *frame.cast::<ndk::ucontext_t>() };
        let fixup = unsafe { super::sys::source_read_fixup(context.uc_mcontext.pc) };
        if fixup != 0 {
            context.uc_mcontext.pc = fixup;
            return;
        }
    }
    if !tlb.is_null() && signo == libc::SIGCHLD {
        // SIGCHLD 会合并。不能因一条自发暂停信号而忽略已经合并的
        // sentry 中断;是否真正上报仍以共享 Context.Interrupt 为准。
        unsafe {
            // Drain on every SIGCHLD: kernel notifications may coalesce with
            // cache synchronization or stop signals from this process.
            if !slot.is_null() {
                let pipe = (*slot).interrupt.load(Ordering::Relaxed);
                if !pipe.is_null() {
                    (*pipe).drain();
                }
            }
            let sequence = (*tlb).code_sync_request.load(Ordering::Acquire);
            (*tlb).code_sync_ack.store(sequence, Ordering::Release);
            (*tlb).pending.fetch_or(INTERRUPT, Ordering::Release);
        }
        return;
    }
    if !tlb.is_null()
        && !frame.is_null()
        && !info.is_null()
        && SIGNALS.contains(&signo)
        // kill/tgkill/运行时异步投递属于宿主信号,不能仅因 native PC
        // 正好落在 guest 指令上而冒充 guest 同步异常。
        && unsafe { (*info).__bindgen_anon_1.__bindgen_anon_1.si_code } > 0
        && unsafe { (*tlb).in_guest.load(Ordering::Acquire) } != 0
    {
        let context = unsafe { &mut *frame.cast::<ndk::ucontext_t>() };
        let tid = super::sys::native_tid();
        let cache = REGISTRY
            .iter()
            .find(|slot| slot.tid.load(Ordering::Acquire) == tid)
            .map(|slot| slot.cache.load(Ordering::Acquire));
        if let Some(cache) = cache.filter(|cache| !cache.is_null())
            && let Some(recipe) = unsafe { &*cache }
                .faults()
                .lookup(HostAddress(context.uc_mcontext.pc))
        {
            let state = unsafe { &*tlb };
            let recovery = recipe.recovery();
            // 先在 altstack 的局部现场完成回译。不能一边持有
            // &mut GuestImage,一边通过 Image 槽回读同一块内存。
            let mut image = crate::abi::GuestImage::default();
            for (index, location) in recovery.registers.iter().enumerate() {
                image.regs[index] = unsafe { recover(*location, state, context) };
            }
            image.sp = unsafe { recover(recovery.sp, state, context) };
            image.tpidr = unsafe { recover(recovery.tpidr, state, context) };
            image.pc = if recipe.instruction_fetch {
                recipe.fetch_target.map_or_else(
                    || state.requested_pc.load(Ordering::Relaxed),
                    |reg| image.regs.get(reg.index() as usize).copied().unwrap_or(0),
                )
            } else {
                recipe.guest_pc.0
            };
            image.pstate = crate::abi::GuestImage::fault_pstate(
                unsafe { ptr::read(ptr::addr_of!((*state.image.get()).pstate)) },
                context.uc_mcontext.pstate,
                state.cpu_flags & crate::abi::engine::CPU_DIT != 0,
            );
            if !unsafe { recover_fp(&mut image, context) } {
                unsafe {
                    fatal();
                }
            }
            for (vector, offset) in &recovery.vector_spills {
                image.vectors[*vector as usize] = unsafe {
                    ptr::read_unaligned(
                        (state as *const EngineTlb)
                            .cast::<u8>()
                            .add(*offset as usize)
                            .cast::<[u8; 16]>(),
                    )
                };
            }
            unsafe {
                ptr::copy_nonoverlapping(info.cast::<u8>(), state.signal_info.get().cast(), 128);
            }
            let saved = unsafe { &mut *state.signal_info.get().cast::<ndk::siginfo>() };
            if recipe.instruction_fetch {
                // radix 保护页是执行端实现细节；窗口外逻辑 PC
                // 属于 guest 未映射取指，而非 guest 页面权限错误。
                saved.__bindgen_anon_1.__bindgen_anon_1.si_code = 1;
            }
            if matches!(
                signo,
                libc::SIGSEGV | libc::SIGBUS | libc::SIGILL | libc::SIGTRAP | libc::SIGFPE
            ) {
                let address = unsafe {
                    saved
                        .__bindgen_anon_1
                        .__bindgen_anon_1
                        ._sifields
                        ._sigfault
                        ._addr as u64
                };
                let logical = if recipe.instruction_fetch
                    || matches!(signo, libc::SIGILL | libc::SIGTRAP | libc::SIGFPE)
                {
                    image.pc
                } else {
                    address.wrapping_sub(state.window_base)
                };
                saved
                    .__bindgen_anon_1
                    .__bindgen_anon_1
                    ._sifields
                    ._sigfault
                    ._addr = logical as *mut c_void;
            }
            state.fault_signo.store(signo as u32, Ordering::Relaxed);
            let logical_address = unsafe {
                saved
                    .__bindgen_anon_1
                    .__bindgen_anon_1
                    ._sifields
                    ._sigfault
                    ._addr as u64
            };
            let code = unsafe { saved.__bindgen_anon_1.__bindgen_anon_1.si_code };
            // Android 内核可能把受保护的投影映射报告为 MAPERR。执行闸和 DBT
            // 页标记共同确认这是我们自己的写保护;guest 真正的只读页从不标记。
            // 标签/对齐故障不能归类为写保护故障。
            let protected_write = signo == libc::SIGSEGV
                && matches!(code, 1 | 2)
                && recipe.write
                && unsafe { &*cache }.protected().contains(logical_address);
            state
                .code_write_fault
                .store(u32::from(protected_write), Ordering::Relaxed);
            state.fault_error.store(
                if recipe.instruction_fetch {
                    (0x20u64 << 26) | 0x07
                } else {
                    unsafe { recover_esr(context) }
                },
                Ordering::Relaxed,
            );
            unsafe {
                ptr::write(state.image.get(), image);
            }
            context.uc_mcontext.regs[28] = tlb as u64;
            context.uc_mcontext.pc = super::asm::fault_return_address().0;
            return;
        }
    }
    unsafe {
        chain(signo, info, frame);
    }
}

unsafe fn recover(location: ValueLocation, tlb: &EngineTlb, frame: &ndk::ucontext_t) -> u64 {
    match location {
        ValueLocation::Hardware(reg) => {
            if reg.index() == 31 {
                0
            } else {
                frame.uc_mcontext.regs[reg.index() as usize]
            }
        }
        ValueLocation::VectorLane { vector, lane } => {
            let Some(bytes) = fpsimd_record(frame) else {
                unsafe {
                    fatal();
                }
            };
            let offset = 16 + vector as usize * 16 + lane as usize * 8;
            u64::from_ne_bytes(bytes[offset..offset + 8].try_into().expect("完整向量半槽"))
        }
        ValueLocation::HardwareSp => frame.uc_mcontext.sp,
        ValueLocation::MappedSp => frame.uc_mcontext.sp.wrapping_sub(tlb.window_base),
        ValueLocation::Mapped(reg) => {
            frame.uc_mcontext.regs[reg.index() as usize].wrapping_sub(tlb.window_base)
        }
        ValueLocation::Image(offset) => unsafe {
            ptr::read_unaligned(
                (tlb as *const EngineTlb)
                    .cast::<u8>()
                    .add(offset as usize)
                    .cast::<u64>(),
            )
        },
        ValueLocation::NativeStack(offset) => unsafe {
            ptr::read_unaligned(
                frame.uc_mcontext.sp.wrapping_add_signed(i64::from(offset)) as *const u64
            )
        },
        ValueLocation::Biased { reg, delta } => {
            frame.uc_mcontext.regs[reg.index() as usize].wrapping_add_signed(delta)
        }
        ValueLocation::Constant(value) => value,
    }
}

fn fpsimd_record(context: &ndk::ucontext_t) -> Option<&[u8]> {
    let data = &context.uc_mcontext.__reserved;
    let mut offset = 0;
    while offset + 8 <= data.len() {
        let magic = u32::from_ne_bytes(data[offset..offset + 4].try_into().ok()?);
        let size = u32::from_ne_bytes(data[offset + 4..offset + 8].try_into().ok()?) as usize;
        if magic == 0 || size < 16 || offset + size > data.len() {
            return None;
        }
        if magic == ndk::FPSIMD_MAGIC && size == 528 {
            return Some(&data[offset..offset + size]);
        }
        offset += size;
    }
    None
}

unsafe fn recover_fp(image: &mut crate::abi::GuestImage, context: &ndk::ucontext_t) -> bool {
    let data = &context.uc_mcontext.__reserved;
    let mut offset = 0;
    while offset + 8 <= data.len() {
        let magic = u32::from_ne_bytes(data[offset..offset + 4].try_into().expect("完整记录头"));
        let size = u32::from_ne_bytes(data[offset + 4..offset + 8].try_into().expect("完整记录头"))
            as usize;
        if magic == 0 || size < 16 || offset + size > data.len() {
            return false;
        }
        if magic == ndk::FPSIMD_MAGIC && size == 528 {
            image.fpsr =
                u32::from_ne_bytes(data[offset + 8..offset + 12].try_into().expect("FPSR"));
            image.fpcr =
                u32::from_ne_bytes(data[offset + 12..offset + 16].try_into().expect("FPCR"));
            unsafe {
                ptr::copy_nonoverlapping(
                    data.as_ptr().add(offset + 16),
                    image.vectors.as_mut_ptr().cast(),
                    512,
                );
            }
            return true;
        }
        offset += size;
    }
    false
}

unsafe fn recover_esr(context: &ndk::ucontext_t) -> u64 {
    let data = &context.uc_mcontext.__reserved;
    let mut offset = 0;
    while offset + 8 <= data.len() {
        let magic = u32::from_ne_bytes(data[offset..offset + 4].try_into().expect("记录头"));
        let size =
            u32::from_ne_bytes(data[offset + 4..offset + 8].try_into().expect("记录长度")) as usize;
        if magic == 0 || size < 16 || offset + size > data.len() {
            return 0;
        }
        if magic == 0x45535201 && size >= 16 {
            return u64::from_ne_bytes(data[offset + 8..offset + 16].try_into().expect("ESR"));
        }
        offset += size;
    }
    0
}

unsafe fn chain(signo: i32, info: *mut ndk::siginfo, frame: *mut c_void) {
    if !(1..=SIGNAL_COUNT as i32).contains(&signo) {
        return;
    }
    let index = signo as usize - 1;
    if !OLD[index].ready.load(Ordering::Acquire) {
        unsafe {
            fatal();
        }
    }
    let old = unsafe { &*OLD[index].value.load(Ordering::Acquire) };
    let handler = if OLD[index].reset.load(Ordering::Acquire) {
        0
    } else {
        unsafe { ptr::addr_of!(old.__bindgen_anon_1).cast::<usize>().read() }
    };
    if handler == 1 {
        return;
    }
    // SIGCHLD 的默认行为是忽略。链式忽略不能撤掉进程的分发器,
    // 否则一次非执行线程的 SIGCHLD 会让后续 guest 中断永久丢失。
    if handler == 0 && signo == libc::SIGCHLD {
        return;
    }
    if handler == 0 {
        let default: ndk::sigaction = unsafe { core::mem::zeroed() };
        unsafe {
            sigaction(signo, &default, ptr::null_mut());
        }
        let pid = super::sys::syscall(libc::SYS_getpid as u64, [0; 6]);
        let tid = super::sys::native_tid();
        let _ = super::sys::syscall(
            libc::SYS_tgkill as u64,
            [pid as u64, tid as u64, signo as u64, 0, 0, 0],
        );
        return;
    }
    if old.sa_flags & libc::SA_RESETHAND != 0 {
        OLD[index].reset.store(true, Ordering::Release);
    }
    let interrupted = if frame.is_null() {
        0
    } else {
        unsafe {
            (*frame.cast::<ndk::ucontext_t>())
                .__bindgen_anon_1
                .uc_sigmask64
                .sig[0]
        }
    };
    let desired = interrupted
        | old.sa_mask.sig[0]
        | if old.sa_flags & libc::SA_NODEFER == 0 {
            1u64 << (signo - 1)
        } else {
            0
        };
    let mut previous = 0u64;
    let _ = super::sys::syscall(
        libc::SYS_rt_sigprocmask as u64,
        [
            libc::SIG_SETMASK as u64,
            &desired as *const u64 as u64,
            &mut previous as *mut u64 as u64,
            8,
            0,
            0,
        ],
    );
    if old.sa_flags & libc::SA_SIGINFO != 0 {
        if let Some(handler) = unsafe { old.__bindgen_anon_1.sa_sigaction } {
            unsafe {
                handler(signo, info, frame);
            }
        }
    } else if let Some(handler) = unsafe { old.__bindgen_anon_1.sa_handler } {
        unsafe {
            handler(signo);
        }
    }
    let _ = super::sys::syscall(
        libc::SYS_rt_sigprocmask as u64,
        [
            libc::SIG_SETMASK as u64,
            &previous as *const u64 as u64,
            0,
            8,
            0,
            0,
        ],
    );
}

unsafe fn fatal() -> ! {
    let _ = super::sys::syscall(libc::SYS_exit_group as u64, [125, 0, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}
