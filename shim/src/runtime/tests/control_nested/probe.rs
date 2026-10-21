use std::sync::atomic::{AtomicI32, AtomicIsize, AtomicU64, AtomicUsize, Ordering};

static ENTRY: AtomicU64 = AtomicU64::new(0);
static READER: AtomicI32 = AtomicI32::new(-1);
static WRITER: AtomicI32 = AtomicI32::new(-1);
static HITS: AtomicUsize = AtomicUsize::new(0);
static COMPLETED: AtomicUsize = AtomicUsize::new(0);
static EMPTIED: AtomicUsize = AtomicUsize::new(0);
static BLOCKED: AtomicI32 = AtomicI32::new(-1);
static WRITE_RESULT: AtomicIsize = AtomicIsize::new(-1);
static POLL_RESULT: AtomicI32 = AtomicI32::new(-1);
static POLL_EVENTS: AtomicI32 = AtomicI32::new(-1);
static ERROR: AtomicI32 = AtomicI32::new(0);
static PC: AtomicU64 = AtomicU64::new(0);

pub(super) struct Probe;

#[derive(Debug)]
pub(super) struct Observation {
    pub hits: usize,
    pub completed: usize,
    pub empty_after_write: usize,
    pub chld_blocked: i32,
    pub write_result: isize,
    pub poll_result: i32,
    pub poll_events: i32,
    pub error: i32,
    pub pc: u64,
}

impl Probe {
    pub fn configure(reader: i32, writer: i32) {
        ENTRY.store(0, Ordering::Release);
        READER.store(reader, Ordering::Relaxed);
        WRITER.store(writer, Ordering::Relaxed);
    }

    pub fn entry(address: u64) {
        ENTRY.store(address, Ordering::Release);
    }

    pub fn observe() -> Observation {
        let completed = COMPLETED.load(Ordering::Acquire);
        Observation {
            completed,
            hits: HITS.load(Ordering::Relaxed),
            empty_after_write: EMPTIED.load(Ordering::Relaxed),
            chld_blocked: BLOCKED.load(Ordering::Relaxed),
            write_result: WRITE_RESULT.load(Ordering::Relaxed),
            poll_result: POLL_RESULT.load(Ordering::Relaxed),
            poll_events: POLL_EVENTS.load(Ordering::Relaxed),
            error: ERROR.load(Ordering::Relaxed),
            pc: PC.load(Ordering::Relaxed),
        }
    }

    pub(super) unsafe extern "C" fn handle(
        _signal: i32,
        _info: *mut libc::siginfo_t,
        raw: *mut libc::c_void,
    ) {
        let entry = ENTRY.load(Ordering::Acquire);
        let pc = unsafe { (*raw.cast::<libc::ucontext_t>()).uc_mcontext.pc };
        if entry == 0 || pc != entry {
            return;
        }
        HITS.fetch_add(1, Ordering::Relaxed);
        PC.store(pc, Ordering::Relaxed);
        let mut mask: libc::sigset_t = unsafe { std::mem::zeroed() };
        let mask_result =
            unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut mask) };
        if mask_result != 0 {
            ERROR.store(mask_result, Ordering::Relaxed);
        }
        BLOCKED.store(
            unsafe { libc::sigismember(&mask, libc::SIGCHLD) },
            Ordering::Relaxed,
        );
        let byte = 0x7bu8;
        let written = unsafe {
            libc::write(
                WRITER.load(Ordering::Relaxed),
                (&byte as *const u8).cast(),
                1,
            )
        };
        WRITE_RESULT.store(written, Ordering::Relaxed);
        if written < 0 {
            ERROR.store(unsafe { Self::errno() }, Ordering::Relaxed);
        }
        // poll只查询、不消费。只有nested handler能在这段callback内读该reader。
        let mut fd = libc::pollfd {
            fd: READER.load(Ordering::Relaxed),
            events: libc::POLLIN,
            revents: 0,
        };
        let polled = unsafe { libc::poll(&mut fd, 1, 0) };
        POLL_RESULT.store(polled, Ordering::Relaxed);
        POLL_EVENTS.store(i32::from(fd.revents), Ordering::Relaxed);
        if polled < 0 {
            ERROR.store(unsafe { Self::errno() }, Ordering::Relaxed);
        }
        if written == 1 && polled == 0 {
            let first = EMPTIED.fetch_add(1, Ordering::Relaxed) == 0;
            if first && BLOCKED.load(Ordering::Relaxed) == 0 {
                // 只写一次固定诊断，旧实现卡住时父进程仍能证明命中过此窗。
                // 不格式化、不分配、不锁；总输出远小于child stderr管道容量。
                let message = b"nested-control callback: wrote=1 poll=0 CHLD-unblocked\n";
                unsafe { libc::write(libc::STDERR_FILENO, message.as_ptr().cast(), message.len()) };
            }
        }
        COMPLETED.fetch_add(1, Ordering::Release);
    }

    unsafe fn errno() -> i32 {
        #[cfg(target_os = "android")]
        {
            unsafe { *libc::__errno() }
        }
        #[cfg(target_os = "linux")]
        {
            unsafe { *libc::__errno_location() }
        }
    }
}
