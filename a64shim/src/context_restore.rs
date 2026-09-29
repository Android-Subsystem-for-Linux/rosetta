//! 通过内核提供的信号帧恢复 systrap 的完整 arm64 客体现场。
//!
//! AArch64 的间接分支必须占用一个通用寄存器；使用信号返回可同时
//! 恢复 x0..x30、SP、PC、PSTATE 和 FPSIMD，而不占用客体寄存器。

use core::{
    ffi::c_void,
    mem::size_of,
    ptr::{self, NonNull},
    sync::atomic::{AtomicI32, AtomicUsize, Ordering},
};

use crate::{
    cbinding::{ndk_signals as ndk, sysmsg as abi},
    error::Error,
    sys::raw_syscall,
};

static SIGNAL: AtomicI32 = AtomicI32::new(0);
static HOST_PID: AtomicI32 = AtomicI32::new(0);
static CONTEXT_LO: AtomicUsize = AtomicUsize::new(0);
static CONTEXT_HI: AtomicUsize = AtomicUsize::new(0);

const CONTEXT_STRIDE: usize = abi::ALLOCATED_SIZEOF_THREAD_CONTEXT_STRUCT as usize;
const FP_PAYLOAD_BYTES: usize = 520;

const _: () = {
    assert!(size_of::<abi::siginfo_t>() == size_of::<ndk::siginfo>());
    assert!(size_of::<abi::user_regs_struct>() == 272);
    assert!(size_of::<ndk::fpsimd_context>() == 528);
    assert!(core::mem::offset_of!(ndk::ucontext_t, uc_mcontext) == 176);
};

/// 选择一个当前没有进程级处理器的实时信号。安装前须初始化 Gum、
/// Go 和 ART 所需的信号处理器，避免覆盖它们。
pub fn install(
    signo: i32,
    context_base: *mut c_void,
    context_bytes: usize,
) -> Result<(), Error> {
    if !(40..=63).contains(&signo) || SIGNAL.load(Ordering::Acquire) != 0 {
        return Err(Error::Signal("信号编号非法或已安装"));
    }
    let lo = context_base as usize;
    let Some(hi) = lo.checked_add(context_bytes) else {
        return Err(Error::Signal("上下文区溢出"));
    };
    if lo == 0
        || lo & (CONTEXT_STRIDE - 1) != 0
        || context_bytes == 0
        || context_bytes % CONTEXT_STRIDE != 0
    {
        return Err(Error::Signal("上下文区未按 systrap 槽对齐"));
    }
    let mut previous: ndk::sigaction = unsafe { core::mem::zeroed() };
    if unsafe { ndk::sigaction(signo, ptr::null(), &mut previous) } != 0 {
        return Err(Error::Signal("查询信号处理器失败"));
    }
    // SIG_IGN is the non-function sentinel address 1. Read the union as an
    // integer so Rust never constructs an invalid function pointer value.
    let previous_handler = unsafe {
        ptr::addr_of!(previous.__bindgen_anon_1)
            .cast::<usize>()
            .read()
    };
    if previous_handler != 0 {
        return Err(Error::Signal("信号已有宿主处理器"));
    }
    let mut action: ndk::sigaction = unsafe { core::mem::zeroed() };
    action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
    action.__bindgen_anon_1.sa_sigaction = Some(restore_handler);
    CONTEXT_LO.store(lo, Ordering::Release);
    CONTEXT_HI.store(hi, Ordering::Release);
    HOST_PID.store(unsafe { libc::getpid() }, Ordering::Release);
    if unsafe { ndk::sigaction(signo, &action, ptr::null_mut()) } != 0 {
        CONTEXT_LO.store(0, Ordering::Release);
        CONTEXT_HI.store(0, Ordering::Release);
        return Err(Error::Signal("安装信号处理器失败"));
    }
    SIGNAL.store(signo, Ordering::Release);
    Ok(())
}

/// worker 原生线程的独立信号栈；持有期间不得移至其他线程。
pub struct AltStack {
    base: NonNull<c_void>,
    bytes: usize,
    _thread_affine: core::marker::PhantomData<std::rc::Rc<()>>,
}

impl AltStack {
    pub fn new() -> Result<Self, Error> {
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if page <= 0 {
            return Err(Error::Signal("无法读取宿主页大小"));
        }
        let guard = page as usize;
        let bytes = guard + 128 * 1024;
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
            return Err(Error::Signal("无法建立信号栈"));
        }
        if unsafe { libc::mprotect(base, guard, libc::PROT_NONE) } != 0 {
            unsafe { libc::munmap(base, bytes) };
            return Err(Error::Signal("无法保护信号栈"));
        }
        let stack = ndk::stack_t {
            ss_sp: unsafe { base.byte_add(guard) },
            ss_flags: 0,
            ss_size: (bytes - guard) as u64,
        };
        if unsafe { ndk::sigaltstack(&stack, ptr::null_mut()) } != 0 {
            unsafe { libc::munmap(base, bytes) };
            return Err(Error::Signal("无法安装信号栈"));
        }
        let Some(base) = NonNull::new(base) else {
            unsafe { libc::munmap(base, bytes) };
            return Err(Error::Signal("信号栈地址为空"));
        };
        Ok(Self {
            base,
            bytes,
            _thread_affine: core::marker::PhantomData,
        })
    }
}

impl Drop for AltStack {
    fn drop(&mut self) {
        let disabled = ndk::stack_t {
            ss_sp: ptr::null_mut(),
            ss_flags: libc::SS_DISABLE,
            ss_size: 0,
        };
        unsafe {
            ndk::sigaltstack(&disabled, ptr::null_mut());
            libc::munmap(self.base.as_ptr(), self.bytes);
        }
    }
}

/// 向当前线程发送携带上下文槽指针的内核实时信号。
/// 成功时内核从处理器写好的信号帧继续执行客体，不返回本函数。
///
/// # Safety
/// ctx 必须是 install 登记区内由 worker 独占的有效 systrap 槽。
pub unsafe fn enter(ctx: *mut c_void) -> Result<(), Error> {
    let signo = SIGNAL.load(Ordering::Acquire);
    if signo == 0 {
        return Err(Error::Signal("尚未安装恢复信号"));
    }
    let pid = HOST_PID.load(Ordering::Acquire);
    let tid = raw_syscall(libc::SYS_gettid as u64, [0; 6]);
    if tid <= 0 {
        return Err(Error::Signal("无法取得宿主 TID"));
    }
    let mut info: abi::siginfo_t = unsafe { core::mem::zeroed() };
    unsafe {
        let top = &mut info.__bindgen_anon_1.__bindgen_anon_1;
        top.si_signo = signo;
        top.si_code = libc::SI_QUEUE;
        top._sifields._rt = abi::__sifields__bindgen_ty_3 {
            _pid: pid,
            _uid: libc::getuid(),
            _sigval: abi::sigval { sival_ptr: ctx },
        };
    }
    let result = raw_syscall(
        libc::SYS_rt_tgsigqueueinfo as u64,
        [
            pid as u64,
            tid as u64,
            signo as u64,
            (&info as *const abi::siginfo_t) as u64,
            0,
            0,
        ],
    );
    if result < 0 {
        return Err(Error::Io {
            reason: "投递恢复信号失败",
            errno: (-result) as i32,
        });
    }
    Err(Error::Signal("恢复信号已投递但没有切换现场"))
}

#[cfg(feature = "probe")]
pub unsafe fn probe_set_regs(ctx: *mut c_void, pc: u64, sp: u64, lr: u64, pstate: u64) {
    let ctx = ctx.cast::<abi::thread_context>();
    unsafe {
        (*ctx).ptregs.regs = [0; 31];
        (*ctx).ptregs.regs[16] = 0x11;
        (*ctx).ptregs.regs[17] = 0x22;
        (*ctx).ptregs.regs[19] = 0x33;
        (*ctx).ptregs.regs[30] = lr;
        (*ctx).ptregs.sp = sp;
        (*ctx).ptregs.pc = pc;
        (*ctx).ptregs.pstate = pstate;
        ptr::write(
            ptr::addr_of_mut!((*ctx).fpstate)
                .cast::<u8>()
                .add(8)
                .cast::<u64>(),
            0x44,
        );
    }
}

unsafe extern "C" fn restore_handler(signo: i32, info: *mut ndk::siginfo, frame: *mut c_void) {
    if signo != SIGNAL.load(Ordering::Acquire) || info.is_null() || frame.is_null() {
        return;
    }
    let info = unsafe { &*(info as *const abi::siginfo_t) };
    let top = unsafe { &info.__bindgen_anon_1.__bindgen_anon_1 };
    if top.si_code != libc::SI_QUEUE {
        return;
    }
    let sender = unsafe { top._sifields._rt._pid };
    if sender != HOST_PID.load(Ordering::Acquire) {
        return;
    }
    let context = unsafe { top._sifields._rt._sigval.sival_ptr as *mut abi::thread_context };
    let addr = context as usize;
    let lo = CONTEXT_LO.load(Ordering::Acquire);
    let hi = CONTEXT_HI.load(Ordering::Acquire);
    if addr < lo
        || addr
            .checked_add(size_of::<abi::thread_context>())
            .is_none_or(|end| end > hi)
        || (addr - lo) % CONTEXT_STRIDE != 0
    {
        return;
    }
    let uc = unsafe { &mut *frame.cast::<ndk::ucontext_t>() };
    let fp = uc
        .uc_mcontext
        .__reserved
        .as_mut_ptr()
        .cast::<ndk::fpsimd_context>();
    if unsafe { (*fp).head.magic } != ndk::FPSIMD_MAGIC
        || unsafe { (*fp).head.size } as usize != size_of::<ndk::fpsimd_context>()
    {
        return;
    }
    let regs = unsafe { ptr::read_volatile(ptr::addr_of!((*context).ptregs)) };
    uc.uc_mcontext.regs = regs.regs;
    uc.uc_mcontext.sp = regs.sp;
    uc.uc_mcontext.pc = regs.pc;
    uc.uc_mcontext.pstate = regs.pstate;
    unsafe {
        ptr::copy_nonoverlapping(
            ptr::addr_of!((*context).fpstate).cast::<u8>(),
            ptr::addr_of_mut!((*fp).fpsr).cast::<u8>(),
            FP_PAYLOAD_BYTES,
        );
    }
}
