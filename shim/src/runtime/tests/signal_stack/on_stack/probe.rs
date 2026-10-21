use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

static REPAIR: AtomicUsize = AtomicUsize::new(0);
static SP: AtomicUsize = AtomicUsize::new(0);
static INTERRUPTED_SP: AtomicUsize = AtomicUsize::new(0);
static RESTORED_SP: AtomicUsize = AtomicUsize::new(0);
static CALLS: AtomicUsize = AtomicUsize::new(0);
static SIGNAL: AtomicI32 = AtomicI32::new(0);
static CODE: AtomicI32 = AtomicI32::new(0);

pub(super) struct TrapProbe {
    previous: libc::sigaction,
}

#[derive(Debug)]
pub(super) struct Observation {
    pub handler_sp: usize,
    pub interrupted_sp: usize,
    pub restored_sp: usize,
    pub calls: usize,
    pub signal: i32,
    pub code: i32,
}

impl TrapProbe {
    pub fn install(on_stack: bool) -> Self {
        let mut previous: libc::sigaction = unsafe { std::mem::zeroed() };
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = Self::handle as *const () as usize;
        action.sa_flags = libc::SA_SIGINFO | if on_stack { libc::SA_ONSTACK } else { 0 };
        unsafe {
            libc::sigemptyset(&mut action.sa_mask);
            assert_eq!(libc::sigaction(libc::SIGTRAP, &action, &mut previous), 0);
        }
        Self { previous }
    }

    pub fn trap(&self, bad_sp: Option<usize>) -> Observation {
        CALLS.store(0, Ordering::Relaxed);
        RESTORED_SP.store(0, Ordering::Relaxed);
        REPAIR.store(usize::from(bad_sp.is_some()), Ordering::Relaxed);
        unsafe {
            if let Some(value) = bad_sp {
                Self::bad_stack(value);
            } else {
                core::arch::asm!("brk #0x51", options(nostack));
            }
        }
        let calls = CALLS.load(Ordering::Acquire);
        Observation {
            calls,
            handler_sp: SP.load(Ordering::Relaxed),
            interrupted_sp: INTERRUPTED_SP.load(Ordering::Relaxed),
            restored_sp: RESTORED_SP.load(Ordering::Relaxed),
            signal: SIGNAL.load(Ordering::Relaxed),
            code: CODE.load(Ordering::Relaxed),
        }
    }

    unsafe extern "C" fn handle(signal: i32, info: *mut libc::siginfo_t, raw: *mut libc::c_void) {
        let sp: usize;
        unsafe {
            core::arch::asm!("mov {sp}, sp", sp = out(reg) sp, options(nomem, nostack, preserves_flags))
        };
        SP.store(sp, Ordering::Relaxed);
        SIGNAL.store(signal, Ordering::Relaxed);
        CODE.store(unsafe { (*info).si_code }, Ordering::Relaxed);
        let context = unsafe { &mut *raw.cast::<libc::ucontext_t>() };
        INTERRUPTED_SP.store(context.uc_mcontext.sp as usize, Ordering::Relaxed);
        if REPAIR.load(Ordering::Relaxed) != 0 {
            let saved = context.uc_mcontext.regs[9];
            context.uc_mcontext.sp = saved;
            RESTORED_SP.store(saved as usize, Ordering::Relaxed);
        }
        context.uc_mcontext.pc += 4;
        CALLS.fetch_add(1, Ordering::Release);
    }

    #[unsafe(naked)]
    unsafe extern "C" fn bad_stack(_value: usize) {
        // 进入后绝不访问当前栈；旧handler从原始x9恢复SP，继续执行ret。
        core::arch::naked_asm!("mov x9, sp", "mov sp, x0", "brk #0x51", "ret");
    }
}

impl Drop for TrapProbe {
    fn drop(&mut self) {
        assert_eq!(
            unsafe { libc::sigaction(libc::SIGTRAP, &self.previous, std::ptr::null_mut()) },
            0
        );
    }
}
