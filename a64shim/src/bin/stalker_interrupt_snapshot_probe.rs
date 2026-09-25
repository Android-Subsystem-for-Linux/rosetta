//! 运行中变换块接受实时信号时，核对内核现场是否仍是 guest 现场。

use core::{
    ffi::c_void,
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
};
use std::{
    alloc::{Layout, alloc_zeroed},
    collections::BTreeMap,
    sync::mpsc,
    time::{Duration, Instant},
};

use a64shim::{
    RosettaSyscallFrame, context_restore, probe_abi as abi, rosetta_exceptor_add_probe,
    rosetta_stalker_body_for_thread_probe, rosetta_stalker_follow_current, rosetta_stalker_init,
    rosetta_stalker_prepare_entry_probe, rosetta_stalker_register_code,
};

fn append_hex(buffer: &mut [u8], used: &mut usize, label: &[u8], value: u64) {
    buffer[*used..*used + label.len()].copy_from_slice(label);
    *used += label.len();
    for shift in (0..16).rev() {
        buffer[*used] = b"0123456789abcdef"[((value >> (shift * 4)) & 15) as usize];
        *used += 1;
    }
    buffer[*used] = b' ';
    *used += 1;
}

unsafe extern "C" fn guard_fault(
    details: *mut abi::GumExceptionDetails,
    _user: *mut c_void,
) -> i32 {
    if details.is_null() {
        unsafe { libc::_exit(126) };
    }
    let context = unsafe { &(*details).context };
    let mut buffer = [0u8; 192];
    let mut used = 0;
    append_hex(&mut buffer, &mut used, b"pc=", context.pc);
    append_hex(
        &mut buffer,
        &mut used,
        b"insn=",
        unsafe { (context.pc as *const u32).read() } as u64,
    );
    append_hex(&mut buffer, &mut used, b"sp=", context.sp);
    append_hex(&mut buffer, &mut used, b"x16=", context.x[16]);
    append_hex(&mut buffer, &mut used, b"x17=", context.x[17]);
    append_hex(&mut buffer, &mut used, b"x19=", context.x[19]);
    append_hex(&mut buffer, &mut used, b"lr=", context.lr);
    buffer[used] = b'\n';
    unsafe { libc::write(2, buffer.as_ptr().cast(), used + 1) };
    unsafe { libc::_exit(0) };
}

const SAMPLES: usize = 64;
const SIGNAL: i32 = 45;
static COUNT: AtomicUsize = AtomicUsize::new(0);
static ATTEMPTS: AtomicUsize = AtomicUsize::new(0);
static BAD_SAFE: AtomicUsize = AtomicUsize::new(0);
static SAFE_LO: AtomicU64 = AtomicU64::new(0);
static SAFE_HI: AtomicU64 = AtomicU64::new(0);
static PC: [AtomicU64; SAMPLES] = [const { AtomicU64::new(0) }; SAMPLES];
static SP: [AtomicU64; SAMPLES] = [const { AtomicU64::new(0) }; SAMPLES];
static X0: [AtomicU64; SAMPLES] = [const { AtomicU64::new(0) }; SAMPLES];
static X16: [AtomicU64; SAMPLES] = [const { AtomicU64::new(0) }; SAMPLES];
static X17: [AtomicU64; SAMPLES] = [const { AtomicU64::new(0) }; SAMPLES];
static X19: [AtomicU64; SAMPLES] = [const { AtomicU64::new(0) }; SAMPLES];

#[unsafe(naked)]
unsafe extern "C" fn guest_loop() -> ! {
    core::arch::naked_asm!(
        "mov x16, #0x111",
        "mov x17, #0x222",
        "mov x19, #0x333",
        "adr x10, 1f",
        "1: .rept 128",
        "add x0, x0, #1",
        ".endr",
        "br x10",
    );
}

unsafe extern "C" fn no_syscall(_frame: *mut RosettaSyscallFrame, _user: *mut c_void) {
    unsafe { libc::_exit(127) };
}

unsafe extern "C" fn snapshot(_signal: i32, _info: *mut libc::siginfo_t, frame: *mut c_void) {
    if frame.is_null() {
        return;
    }
    let regs = unsafe { &(*frame.cast::<abi::ucontext_t>()).uc_mcontext };
    if regs.pc < SAFE_LO.load(Ordering::Relaxed) || regs.pc >= SAFE_HI.load(Ordering::Relaxed) {
        ATTEMPTS.fetch_add(1, Ordering::Release);
        return;
    }
    if regs.regs[16] != 0x111 || regs.regs[17] != 0x222 || regs.regs[19] != 0x333 {
        BAD_SAFE.fetch_add(1, Ordering::Relaxed);
        ATTEMPTS.fetch_add(1, Ordering::Release);
        return;
    }
    let idx = COUNT.load(Ordering::Relaxed);
    if idx >= SAMPLES {
        ATTEMPTS.fetch_add(1, Ordering::Release);
        return;
    }
    PC[idx].store(regs.pc, Ordering::Relaxed);
    SP[idx].store(regs.sp, Ordering::Relaxed);
    X0[idx].store(regs.regs[0], Ordering::Relaxed);
    X16[idx].store(regs.regs[16], Ordering::Relaxed);
    X17[idx].store(regs.regs[17], Ordering::Relaxed);
    X19[idx].store(regs.regs[19], Ordering::Relaxed);
    COUNT.store(idx + 1, Ordering::Release);
    ATTEMPTS.fetch_add(1, Ordering::Release);
}

fn install_handler() {
    let mut action: libc::sigaction = unsafe { core::mem::zeroed() };
    action.sa_sigaction = snapshot as *const () as usize;
    action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
    assert_eq!(unsafe { libc::sigemptyset(&mut action.sa_mask) }, 0);
    assert_eq!(
        unsafe { libc::sigaction(SIGNAL, &action, core::ptr::null_mut()) },
        0
    );
}

fn main() {
    let guard_sp = std::env::args().any(|arg| arg == "--guard-sp");
    let stalker = rosetta_stalker_init(Some(no_syscall), core::ptr::null_mut());
    assert!(!stalker.is_null());
    let source = guest_loop as *const () as u64;
    assert_eq!(
        unsafe { rosetta_stalker_register_code(stalker, source, 532) },
        0
    );
    if guard_sp {
        assert_eq!(
            unsafe { rosetta_exceptor_add_probe(Some(guard_fault), core::ptr::null_mut()) },
            0
        );
    }
    let entry_frame = if guard_sp {
        let layout = Layout::from_size_align(4096, 4096).unwrap();
        let frame = unsafe { alloc_zeroed(layout) };
        assert!(!frame.is_null());
        context_restore::install(44, frame.cast(), 4096).unwrap();
        frame as usize
    } else {
        0
    };
    install_handler();
    let (sender, receiver) = mpsc::channel();
    let raw_stalker = stalker as usize;
    std::thread::spawn(move || {
        let _alt = context_restore::AltStack::new().unwrap();
        assert_eq!(
            unsafe { rosetta_stalker_follow_current(raw_stalker as *mut _) },
            0
        );
        let tid = unsafe { libc::syscall(libc::SYS_gettid) as i32 };
        sender.send(tid).unwrap();
        if guard_sp {
            let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) as usize };
            let mapping = unsafe {
                libc::mmap(
                    core::ptr::null_mut(),
                    page * 2,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                    -1,
                    0,
                )
            };
            assert_ne!(mapping, libc::MAP_FAILED);
            assert_eq!(unsafe { libc::mprotect(mapping, page, libc::PROT_NONE) }, 0);
            let body =
                unsafe { rosetta_stalker_prepare_entry_probe(raw_stalker as *mut _, source) };
            assert_ne!(body, 0);
            let frame = entry_frame as *mut abi::thread_context;
            unsafe {
                (*frame).ptregs.pc = body;
                (*frame).ptregs.sp = mapping as u64 + page as u64;
                context_restore::enter(frame.cast()).unwrap();
            }
        }
        unsafe { guest_loop() }
    });
    let tid = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let safe_lo = loop {
        let body =
            unsafe { rosetta_stalker_body_for_thread_probe(stalker, tid as u64, source + 16) };
        if body != 0 {
            break body;
        }
        assert!(Instant::now() < deadline, "客体循环块未编译");
        std::thread::yield_now();
    };
    SAFE_LO.store(safe_lo, Ordering::Release);
    SAFE_HI.store(safe_lo + 128 * 4, Ordering::Release);
    println!("guest loop source={:#x} body={safe_lo:#x}", source + 16);
    let pid = unsafe { libc::getpid() };
    for expected in 0..1000 {
        if COUNT.load(Ordering::Acquire) >= SAMPLES {
            break;
        }
        std::thread::sleep(Duration::from_micros(((expected * 37) % 997 + 1) as u64));
        assert_eq!(
            unsafe { libc::syscall(libc::SYS_tgkill, pid, tid, SIGNAL) },
            0
        );
        let deadline = Instant::now() + Duration::from_secs(1);
        while ATTEMPTS.load(Ordering::Acquire) <= expected {
            assert!(Instant::now() < deadline, "信号现场采样超时");
            std::thread::yield_now();
        }
    }
    assert_eq!(COUNT.load(Ordering::Acquire), SAMPLES, "安全点重试未收敛");
    let mut pcs: BTreeMap<u64, usize> = BTreeMap::new();
    let mut modified = 0;
    for i in 0..SAMPLES {
        let pc = PC[i].load(Ordering::Relaxed);
        *pcs.entry(pc).or_default() += 1;
        if X16[i].load(Ordering::Relaxed) != 0x111
            || X17[i].load(Ordering::Relaxed) != 0x222
            || X19[i].load(Ordering::Relaxed) != 0x333
        {
            modified += 1;
        }
    }
    println!(
        "accepted={SAMPLES} attempts={} rejected={} bad_safe={} distinct_pc={} modified_regs={modified}",
        ATTEMPTS.load(Ordering::Relaxed),
        ATTEMPTS.load(Ordering::Relaxed) - SAMPLES,
        BAD_SAFE.load(Ordering::Relaxed),
        pcs.len(),
    );
    for (pc, count) in pcs {
        println!("pc={pc:#x} count={count}");
    }
    println!(
        "first sp={:#x} x0={:#x} last_x0={:#x} x16={:#x} x17={:#x} x19={:#x}",
        SP[0].load(Ordering::Relaxed),
        X0[0].load(Ordering::Relaxed),
        X0[SAMPLES - 1].load(Ordering::Relaxed),
        X16[0].load(Ordering::Relaxed),
        X17[0].load(Ordering::Relaxed),
        X19[0].load(Ordering::Relaxed)
    );
    unsafe { libc::_exit(if modified == 0 { 0 } else { 2 }) };
}
