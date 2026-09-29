//! 研究信号全帧能否直接进入 Gum 已缓存代码块的变换体。

use std::{
    alloc::{Layout, alloc_zeroed},
    ffi::c_void,
    sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering},
};

use a64shim::{
    RosettaStalker, RosettaSyscallFrame, context_restore, probe_abi as abi,
    rosetta_exceptor_add_probe, rosetta_stalker_clear_cache_probe,
    rosetta_stalker_clear_switch_probe, rosetta_stalker_follow_current,
    rosetta_stalker_get_guest_tls, rosetta_stalker_init, rosetta_stalker_invalidate_code,
    rosetta_stalker_prepare_entry_probe, rosetta_stalker_register_code,
    rosetta_stalker_request_switch_probe, rosetta_stalker_set_dispatch_probe,
    rosetta_stalker_set_guest_tls, rosetta_stalker_set_native_stack_probe,
    rosetta_stalker_transform_count_probe,
};

static STALKER: AtomicPtr<RosettaStalker> = AtomicPtr::new(core::ptr::null_mut());
static SOURCE: AtomicU64 = AtomicU64::new(0);
static TAIL: AtomicU64 = AtomicU64::new(0);
static STACK_TOP: AtomicU64 = AtomicU64::new(0);
static HOST_TP: AtomicU64 = AtomicU64::new(0);
static HOST_X18: AtomicU64 = AtomicU64::new(0);
static PHASE: AtomicU32 = AtomicU32::new(0);
static WARM_TRANSFORMS: AtomicU64 = AtomicU64::new(0);
static EXPECT_RECOMPILE: AtomicBool = AtomicBool::new(false);
static EXPECT_GUEST_X18: AtomicBool = AtomicBool::new(false);
static EXPECT_JIT_X9: AtomicU64 = AtomicU64::new(0);
static SWITCH_MODE: AtomicBool = AtomicBool::new(false);
static REGION_BASE: AtomicU64 = AtomicU64::new(0);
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

unsafe extern "C" fn bad_sp_fault(
    details: *mut abi::GumExceptionDetails,
    _user: *mut c_void,
) -> i32 {
    if details.is_null() {
        unsafe { libc::_exit(126) };
    }
    let details = unsafe { &*details };
    let context = &details.context;
    let native = unsafe { &*details.native_context.cast::<abi::ucontext_t>() };
    let mut buffer = [0u8; 224];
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
    append_hex(&mut buffer, &mut used, b"native_pc=", native.uc_mcontext.pc);
    append_hex(
        &mut buffer,
        &mut used,
        b"expected_sp=",
        STACK_TOP.load(Ordering::Relaxed),
    );
    buffer[used] = b'\n';
    used += 1;
    unsafe { libc::write(2, buffer.as_ptr().cast(), used) };
    unsafe { libc::_exit(0) };
}

fn install_bad_sp_inspector() {
    assert_eq!(
        unsafe { rosetta_exceptor_add_probe(Some(bad_sp_fault), core::ptr::null_mut()) },
        0
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_svc() -> u64 {
    core::arch::naked_asm!(
        "mov x8, #172",
        "svc #0",
        "cbz x0, 1f",
        "b {tail}",
        "1:",
        "ret",
        tail = sym guest_tail,
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_tail() -> ! {
    core::arch::naked_asm!("mov x8, #172", "svc #0", "brk #0");
}

unsafe extern "C" fn inspect(frame: *mut RosettaSyscallFrame, _user: *mut core::ffi::c_void) {
    let frame = unsafe { &mut *frame };
    let phase = PHASE.load(Ordering::Acquire);
    if phase == 0 {
        frame.x[0] = 0;
        return;
    }
    if phase == 2 {
        let mut guest_tls = 0;
        let tls_ok = unsafe {
            rosetta_stalker_get_guest_tls(STALKER.load(Ordering::Acquire), &mut guest_tls)
        } == 0
            && guest_tls == 0xbeef;
        let ok = frame.pc == TAIL.load(Ordering::Relaxed) + 4
            && frame.x[0] == 1
            && (EXPECT_JIT_X9.load(Ordering::Acquire) == 0
                || frame.x[9] == EXPECT_JIT_X9.load(Ordering::Acquire))
            && frame.x[18]
                == if EXPECT_GUEST_X18.load(Ordering::Acquire) {
                    0x118
                } else {
                    HOST_X18.load(Ordering::Relaxed)
                }
            && frame.x[19] == 0x113
            && tls_ok;
        println!(
            "cache_entry second_block={} pc={:#x} x19={:#x} tls={:#x}",
            ok, frame.pc, frame.x[19], guest_tls
        );
        std::process::exit(if ok { 0 } else { 1 });
    }
    let mut ok = frame.pc == SOURCE.load(Ordering::Relaxed) + 4
        && frame.sp == STACK_TOP.load(Ordering::Relaxed)
        && frame.nzcv & 0xf000_0000 == 0x4000_0000;
    for i in 0..31 {
        if i == 8 || i == 18 || (i == 9 && EXPECT_JIT_X9.load(Ordering::Acquire) != 0) {
            continue;
        }
        ok &= frame.x[i] == 0x100 + i as u64;
    }
    ok &= frame.x[8] == 172;
    if EXPECT_JIT_X9.load(Ordering::Acquire) != 0 {
        ok &= frame.x[9] == EXPECT_JIT_X9.load(Ordering::Acquire);
    }
    ok &= frame.x[18]
        == if EXPECT_GUEST_X18.load(Ordering::Acquire) {
            0x118
        } else {
            HOST_X18.load(Ordering::Relaxed)
        };
    ok &= frame.v[0][0] == 0x44 && frame.v[31][0] == 0x55;
    let fpsr: u64;
    let fpcr: u64;
    let tp: u64;
    unsafe {
        core::arch::asm!("mrs {}, fpsr", out(reg) fpsr);
        core::arch::asm!("mrs {}, fpcr", out(reg) fpcr);
        core::arch::asm!("mrs {}, tpidr_el0", out(reg) tp);
    }
    ok &= fpsr & (1 << 27) != 0 && fpcr & (1 << 22) != 0;
    ok &= tp == HOST_TP.load(Ordering::Relaxed);
    let mut guest_tls = 0;
    ok &= unsafe { rosetta_stalker_get_guest_tls(STALKER.load(Ordering::Acquire), &mut guest_tls) }
        == 0;
    ok &= guest_tls == 0xbeef;
    let transforms =
        unsafe { rosetta_stalker_transform_count_probe(STALKER.load(Ordering::Acquire)) };
    let before = WARM_TRANSFORMS.load(Ordering::Acquire);
    ok &= if EXPECT_RECOMPILE.load(Ordering::Acquire) {
        transforms > before
    } else {
        transforms == before
    };
    println!(
        "cache_entry first_block={} pc={:#x} x16={:#x} x17={:#x} x19={:#x} fpsr={:#x} fpcr={:#x} tls={:#x}",
        ok, frame.pc, frame.x[16], frame.x[17], frame.x[19], fpsr, fpcr, guest_tls
    );
    if !ok {
        std::process::exit(1);
    }
    frame.x[0] = 1;
    PHASE.store(2, Ordering::Release);
    if SWITCH_MODE.load(Ordering::Acquire) {
        assert_eq!(
            unsafe { rosetta_stalker_request_switch_probe(STALKER.load(Ordering::Acquire)) },
            0
        );
    }
}

fn fill_context(ctx: *mut abi::thread_context, body: u64, x18: u64) {
    unsafe {
        for i in 0..31 {
            (*ctx).ptregs.regs[i] = 0x100 + i as u64;
        }
        (*ctx).ptregs.regs[18] = x18;
        (*ctx).ptregs.sp = STACK_TOP.load(Ordering::Acquire);
        (*ctx).ptregs.pc = body;
        (*ctx).ptregs.pstate = 0x4000_0000;
        (&mut (*ctx).fpstate)[..4].copy_from_slice(&(1u32 << 27).to_le_bytes());
        (&mut (*ctx).fpstate)[4..8].copy_from_slice(&(1u32 << 22).to_le_bytes());
        (*ctx).fpstate[8] = 0x44;
        (*ctx).fpstate[8 + 31 * 16] = 0x55;
    }
}

extern "C" fn switch_dispatch() -> ! {
    eprintln!("entry: native dispatcher reached");
    let stalker = STALKER.load(Ordering::Acquire);
    assert!(!stalker.is_null());
    unsafe { rosetta_stalker_clear_switch_probe(stalker) };
    let tail = guest_tail as *const () as u64;
    let body = unsafe { rosetta_stalker_prepare_entry_probe(stalker, tail) };
    assert_ne!(body, 0);
    let x18 = if EXPECT_GUEST_X18.load(Ordering::Acquire) {
        0x118
    } else {
        HOST_X18.load(Ordering::Acquire)
    };
    let ctx = (REGION_BASE.load(Ordering::Acquire) + 4096) as *mut abi::thread_context;
    fill_context(ctx, body, x18);
    unsafe { (*ctx).ptregs.regs[0] = 1 };
    unsafe { context_restore::enter(ctx.cast()).unwrap() };
    panic!("dispatcher returned after full entry");
}

fn main() {
    eprintln!("entry: init");
    let stalker = rosetta_stalker_init(Some(inspect), core::ptr::null_mut());
    assert!(!stalker.is_null());
    STALKER.store(stalker, Ordering::Release);
    let switch = std::env::args().any(|arg| arg == "--switch");
    SWITCH_MODE.store(switch, Ordering::Release);
    if switch {
        assert_eq!(
            unsafe { rosetta_stalker_set_dispatch_probe(stalker, switch_dispatch as usize as u64) },
            0
        );
        let mut native_stack = vec![0u8; 128 * 1024].into_boxed_slice();
        let top = ((native_stack.as_mut_ptr() as usize + native_stack.len()) & !15) as u64;
        assert_eq!(
            unsafe { rosetta_stalker_set_native_stack_probe(stalker, top) },
            0
        );
        core::mem::forget(native_stack);
    }
    let jit = std::env::args().any(|arg| arg == "--jit-mutate");
    let mut jit_page = core::ptr::null_mut();
    let source = if jit {
        jit_page = unsafe {
            libc::mmap(
                core::ptr::null_mut(),
                4096,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(jit_page, libc::MAP_FAILED);
        let code = jit_page.cast::<u32>();
        let instructions = [
            0xd280_0029, // mov x9, #1
            0xd280_1588, // mov x8, #172
            0xd400_0001, // svc #0
            0xb400_0080, // cbz x0, ret
            0xd280_1588, // mov x8, #172
            0xd400_0001, // svc #0
            0xd420_0000, // brk #0
            0xd65f_03c0, // ret
        ];
        unsafe { core::ptr::copy_nonoverlapping(instructions.as_ptr(), code, instructions.len()) };
        unsafe { rosetta_stalker_clear_cache_probe(jit_page as u64, 32) };
        assert_eq!(
            unsafe { libc::mprotect(jit_page, 4096, libc::PROT_READ | libc::PROT_EXEC) },
            0
        );
        let pc = jit_page as u64;
        SOURCE.store(pc + 4, Ordering::Relaxed);
        TAIL.store(pc + 16, Ordering::Relaxed);
        assert_eq!(unsafe { rosetta_stalker_register_code(stalker, pc, 32) }, 0);
        pc
    } else {
        let pc = guest_svc as *const () as u64;
        SOURCE.store(pc, Ordering::Relaxed);
        let tail = guest_tail as *const () as u64;
        TAIL.store(tail, Ordering::Relaxed);
        assert_eq!(unsafe { rosetta_stalker_register_code(stalker, pc, 20) }, 0);
        assert_eq!(
            unsafe { rosetta_stalker_register_code(stalker, tail, 12) },
            0
        );
        pc
    };

    let mut stack = vec![0u8; 128 * 1024].into_boxed_slice();
    let stack_top = if std::env::args().any(|arg| arg == "--bad-sp") {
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
        mapping as u64 + page as u64
    } else {
        ((stack.as_mut_ptr() as usize + stack.len()) & !15) as u64
    };
    STACK_TOP.store(stack_top, Ordering::Relaxed);
    let tp: u64;
    let x18: u64;
    unsafe {
        core::arch::asm!("mrs {}, tpidr_el0", out(reg) tp);
        core::arch::asm!("mov {}, x18", out(reg) x18);
    }
    HOST_TP.store(tp, Ordering::Relaxed);
    HOST_X18.store(x18, Ordering::Relaxed);
    let guest_x18 = std::env::args().any(|arg| arg == "--guest-x18");
    EXPECT_GUEST_X18.store(guest_x18, Ordering::Release);

    let context_bytes = if switch { 8192 } else { 4096 };
    let layout = Layout::from_size_align(context_bytes, 4096).unwrap();
    let region = unsafe { alloc_zeroed(layout) };
    assert!(!region.is_null());
    REGION_BASE.store(region as u64, Ordering::Release);
    eprintln!("entry: install signal");
    context_restore::install(44, region.cast(), context_bytes).unwrap();
    let _alt = context_restore::AltStack::new().unwrap();
    if std::env::args().any(|arg| arg == "--inspect-bad-sp") {
        install_bad_sp_inspector();
    }
    assert_eq!(unsafe { rosetta_stalker_set_guest_tls(stalker, 0xbeef) }, 0);
    eprintln!("entry: follow");
    assert_eq!(unsafe { rosetta_stalker_follow_current(stalker) }, 0);
    let cold = jit || std::env::args().any(|arg| arg == "--cold");
    if !cold {
        eprintln!("entry: warm guest");
        assert_eq!(unsafe { guest_svc() }, 0);
    }
    eprintln!("entry: prepare entry");
    let mut body = unsafe { rosetta_stalker_prepare_entry_probe(stalker, source) };
    assert_ne!(body, 0);
    let before = unsafe { rosetta_stalker_transform_count_probe(stalker) };
    WARM_TRANSFORMS.store(before, Ordering::Release);
    if std::env::args().any(|arg| arg == "--invalidate-control") {
        eprintln!("entry: control thread invalidate");
        let raw_stalker = stalker as usize;
        let raw_jit_page = jit_page as usize;
        std::thread::spawn(move || {
            if jit {
                let page = raw_jit_page as *mut c_void;
                assert_eq!(
                    unsafe { libc::mprotect(page, 4096, libc::PROT_READ | libc::PROT_WRITE) },
                    0
                );
                unsafe { page.cast::<u32>().write_volatile(0xd280_0049) }; // mov x9, #2
                unsafe { rosetta_stalker_clear_cache_probe(page as u64, 32) };
                assert_eq!(
                    unsafe { libc::mprotect(page, 4096, libc::PROT_READ | libc::PROT_EXEC) },
                    0
                );
                EXPECT_JIT_X9.store(2, Ordering::Release);
            }
            assert_eq!(
                unsafe {
                    rosetta_stalker_invalidate_code(
                        raw_stalker as *mut _,
                        source,
                        if jit { 32 } else { 20 },
                    )
                },
                0
            );
        })
        .join()
        .unwrap();
        eprintln!("entry: control invalidated");
        eprintln!("entry: prepare invalidated entry");
        body = unsafe { rosetta_stalker_prepare_entry_probe(stalker, source) };
        assert_ne!(body, 0);
        EXPECT_RECOMPILE.store(true, Ordering::Release);
    }
    PHASE.store(1, Ordering::Release);
    println!("entry source={source:#x} body={body:#x} warm_transforms={before}");

    let ctx = region.cast::<abi::thread_context>();
    // 负面对照：信号返回到源地址是否会自动进入已启用的 Stalker。
    // 该选项只在设备探针中使用；正式入口仍取预编译体地址。
    let entry_pc = if std::env::args().any(|arg| arg == "--source-entry") {
        source
    } else {
        body
    };
    fill_context(ctx, entry_pc, if guest_x18 { 0x118 } else { x18 });
    unsafe { context_restore::enter(ctx.cast()).unwrap() };
    panic!("signal entry returned");
}
